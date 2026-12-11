// Fail closed (review I1, N4): a control that acts on the station can only be lit by the app
// core's one rule. This scans every Dart file under lib/ (not only the parts) for the ways
// round that rule, so a screen written later by another track is held to it too.

import 'dart:io';

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/hold_to_confirm.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

/// Source without `//` comments, so a rule mentioned in a comment is not a breach.
String code(String source) =>
    source.split('\n').where((l) => !l.trimLeft().startsWith('//')).join('\n');

/// The text of every call `name(...)` in [source], brackets matched.
List<String> callsOf(String name, String source) {
  final found = <String>[];
  var from = 0;
  while (true) {
    final at = source.indexOf('$name(', from);
    if (at < 0) return found;
    var depth = 1;
    var i = at + name.length + 1;
    while (depth > 0 && i < source.length) {
      final ch = source[i];
      if (ch == '(') depth++;
      if (ch == ')') depth--;
      i++;
    }
    found.add(source.substring(at, i));
    from = i;
  }
}

/// What a control that does not act on the station must never do.
final RegExp sendsACommand = RegExp(
  r'CommandSender|CommandRequest|\.send\(|\.press\(|\.tryAgain\(|postCommand|AiredControl\.',
);

/// The breaches in one file: (what, the text).
List<String> breaches(String path, String source) {
  final found = <String>[];
  final src = code(source);
  final inCore = path.startsWith('lib/core/');
  // 1. Only the core's rule may say a control is on.
  if (!inCore && RegExp(r'\bControlState\s*\(').hasMatch(src)) {
    found.add('$path: builds a ControlState itself; only controlState(...) in lib/core may');
  }
  // 2. No named "always on" value to hand to a station control.
  if (RegExp(r'\balwaysOn\b').hasMatch(src)) {
    found.add('$path: has an "alwaysOn" value');
  }
  // 3. No part gives the control or the level a default.
  if (RegExp(r'this\.(control|level)\s*=').hasMatch(src)) {
    found.add('$path: gives control or level a default');
  }
  // 4. A control marked as not acting on the station must not send a command.
  for (final call in callsOf('BigButton.local', src)) {
    final m = sendsACommand.firstMatch(call);
    if (m != null) {
      found.add('$path: a BigButton.local sends a command (${m.group(0)}): '
          '${call.split('\n').first}');
    }
  }
  return found;
}

void main() {
  group('the scan itself', () {
    test('catches each way round the rule', () {
      expect(breaches('lib/features/x.dart', 'final c = ControlState(enabled: true);'),
          hasLength(1));
      expect(breaches('lib/features/x.dart', 'const c = const ControlState (enabled: true);'),
          hasLength(1));
      expect(breaches('lib/features/x.dart', 'BigButton(control: alwaysOn)'), hasLength(1));
      expect(breaches('lib/ui/parts/x.dart', 'this.level = Freshness.live,'), hasLength(1));
      expect(
        breaches('lib/features/x.dart',
            'BigButton.local(label: a, onPressed: () => sender.send(sender.press(r)))'),
        hasLength(1),
      );
      expect(
        breaches('lib/features/x.dart',
            'BigButton.local(\n label: a,\n onPressed: () => go(CommandRequest.stop()),\n)'),
        hasLength(1),
      );
    });
    test('lets the proper forms through', () {
      expect(breaches('lib/core/live/screen_rules.dart', 'return ControlState(enabled: true);'),
          isEmpty);
      expect(
        breaches('lib/features/x.dart', '''
// ControlState(enabled: true) would be wrong here.
final ControlState s = controlState(AiredControl.skip, level);
BigButton(label: a, control: AiredControl.skip, level: level, onPressed: () => sender.send(p));
BigButton.local(label: b, onPressed: openMenu);
'''),
        isEmpty,
      );
    });
  });

  test('nothing under lib/ lights a station control except through the core\'s rule', () {
    final files = Directory('lib')
        .listSync(recursive: true)
        .whereType<File>()
        .where((f) => f.path.endsWith('.dart'))
        .toList();
    expect(files.length, greaterThan(20));
    final found = <String>[];
    for (final f in files) {
      found.addAll(breaches(f.path.replaceAll(r'\', '/'), f.readAsStringSync()));
    }
    expect(found, isEmpty, reason: found.join('\n'));
  });

  test('the station forms require the control and the level (no default exists)', () {
    final big = File('lib/ui/parts/big_button.dart').readAsStringSync();
    final hold = File('lib/ui/parts/hold_to_confirm.dart').readAsStringSync();
    final card = File('lib/ui/parts/alarm_card.dart').readAsStringSync();
    expect(big, contains('required AiredControl this.control'));
    expect('required Freshness this.level'.allMatches(big), hasLength(2));
    expect(hold, contains('required this.control'));
    expect(hold, contains('required this.level'));
    expect(card, contains('required this.level'));
  });

  group('every control of the core\'s list, at every staleness level', () {
    for (final control in AiredControl.values) {
      for (final level in Freshness.values) {
        final want = controlState(control, level);
        testWidgets('${control.name} while ${level.name}: the button is '
            '${want.enabled ? 'on' : 'off'}, as the rule says', (tester) async {
          var presses = 0;
          await pumpPart(
            tester,
            BigButton(
              label: 'GO',
              kind: BigButtonKind.main,
              control: control,
              level: level,
              onPressed: () => presses++,
            ),
          );
          await tester.tap(find.text('GO'));
          expect(presses, want.enabled ? 1 : 0);
          expect(tester.widget<ButtonBox>(find.byType(ButtonBox)).off, !want.enabled);
        });
      }
    }

    testWidgets('a control with no name in the list yet is off unless live', (tester) async {
      for (final level in Freshness.values) {
        var presses = 0;
        await pumpPart(
          tester,
          BigButton.actsOnPicture(label: 'SEEN', level: level, onPressed: () => presses++),
        );
        await tester.tap(find.text('SEEN'));
        expect(presses, level.isLive ? 1 : 0, reason: level.name);
      }
    });

    testWidgets('a hold-to-confirm follows the same rule', (tester) async {
      for (final control in [AiredControl.stop, AiredControl.liveOn, AiredControl.endRemote]) {
        for (final level in Freshness.values) {
          await pumpPart(
            tester,
            HoldToConfirmButton(
              label: 'HOLD',
              sentence: 'What will happen.',
              action: control,
              control: control,
              level: level,
              onConfirmed: () {},
            ),
          );
          expect(tester.widget<ButtonBox>(find.byType(ButtonBox)).off,
              !controlState(control, level).enabled,
              reason: '${control.name} ${level.name}');
        }
      }
    });

    testWidgets('a control that does not act on the station cannot look like one that does',
        (tester) async {
      await pumpPart(tester, BigButton.local(label: 'Menu', onPressed: () {}));
      final button = tester.widget<BigButton>(find.byType(BigButton));
      expect(button.kind, BigButtonKind.plain);
      expect(button.waiting, isFalse);
    });
  });
}
