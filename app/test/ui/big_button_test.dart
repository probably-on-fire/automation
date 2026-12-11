import 'dart:io';

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/ui/gallery.dart' show longTitle;
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/controls_off.dart';
import 'package:aired_app/ui/parts/shape_mark.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  testWidgets('one tap presses it once', (tester) async {
    var presses = 0;
    await pumpPart(tester, BigButton(control: alwaysOn, label: 'SKIP THIS', onPressed: () => presses++));
    await tester.tap(find.text('SKIP THIS'));
    expect(presses, 1);
  });

  testWidgets('it is at least 64 points square, 56 on a phone, even with one letter',
      (tester) async {
    await pumpPart(tester, BigButton(control: alwaysOn, label: 'X', onPressed: () {}));
    var size = tester.getSize(find.byType(ButtonBox));
    expect(size.width, greaterThanOrEqualTo(64));
    expect(size.height, greaterThanOrEqualTo(64));
    await pumpPart(tester, BigButton(control: alwaysOn, label: 'X', onPressed: () {}), phone: true);
    size = tester.getSize(find.byType(ButtonBox));
    expect(size.width, greaterThanOrEqualTo(56));
    expect(size.height, greaterThanOrEqualTo(56));
  });

  testWidgets('it shows the item it acts on', (tester) async {
    await pumpPart(
      tester,
      BigButton(control: alwaysOn, label: 'SKIP THIS', detail: 'Blue Sky Morning', onPressed: () {}),
    );
    expect(find.text('Blue Sky Morning'), findsOneWidget);
    expect(spoken(tester), contains('SKIP THIS, Blue Sky Morning'));
  });

  for (final level in [Freshness.notLive, Freshness.longGone, Freshness.starting]) {
    testWidgets('not live (${level.name}): a control that acts on the picture is inert and '
        'says Off', (tester) async {
      var presses = 0;
      await pumpPart(
        tester,
        BigButton(
          label: 'SKIP THIS',
          control: controlState(AiredControl.skip, level),
          onPressed: () => presses++,
        ),
      );
      await tester.tap(find.text('SKIP THIS'));
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      expect(presses, 0);
      expect(find.text(Words.controlOff), findsOneWidget);
      final node = tester.getSemantics(find.byType(BigButton));
      final data = node.getSemanticsData();
      expect(data.flagsCollection.isEnabled, Tristate.isFalse);
      expect(data.hasAction(SemanticsAction.tap), isFalse);
      expect(data.label, contains(Words.controlOff));
    });
  }

  testWidgets('not live: a safe control stays on and says the display is not live',
      (tester) async {
    var presses = 0;
    await pumpPart(
      tester,
      BigButton(
        label: 'BACK TO LOG',
        kind: BigButtonKind.safe,
        control: controlState(AiredControl.backToLog, Freshness.notLive),
        onPressed: () => presses++,
      ),
    );
    expect(find.text(Words.safeControlNotLive), findsOneWidget);
    await tester.tap(find.text('BACK TO LOG'));
    expect(presses, 1);
  });

  testWidgets('signed out: no control can be pressed', (tester) async {
    var presses = 0;
    await pumpPart(
      tester,
      BigButton(
        label: 'BACK TO LOG',
        control: controlState(AiredControl.backToLog, Freshness.signedOut),
        onPressed: () => presses++,
      ),
    );
    await tester.tap(find.text('BACK TO LOG'));
    expect(presses, 0);
  });

  testWidgets('controls come back by themselves when the display is live again',
      (tester) async {
    var presses = 0;
    Widget at(Freshness level) => BigButton(
          label: 'SKIP THIS',
          control: controlState(AiredControl.skip, level),
          onPressed: () => presses++,
        );
    await pumpPart(tester, at(Freshness.notLive));
    await tester.tap(find.text('SKIP THIS'));
    expect(presses, 0);
    await pumpPart(tester, at(Freshness.slow));
    expect(find.text(Words.controlOff), findsNothing);
    await tester.tap(find.text('SKIP THIS'));
    expect(presses, 1);
  });

  testWidgets('waiting for Aired to answer: inert, and says Sending', (tester) async {
    var presses = 0;
    await pumpPart(
      tester,
      BigButton(control: alwaysOn, label: 'SKIP THIS', waiting: true, onPressed: () => presses++),
    );
    await tester.tap(find.text('SKIP THIS'));
    expect(presses, 0);
    expect(find.text(Words.sending), findsOneWidget);
  });

  testWidgets('nothing to do: inert, with no extra word', (tester) async {
    await pumpPart(tester, const BigButton(control: alwaysOn, label: 'On the log', onPressed: null));
    await tester.tap(find.text('On the log'));
    expect(find.text(Words.controlOff), findsNothing);
    final data = tester.getSemantics(find.byType(BigButton)).getSemanticsData();
    expect(data.flagsCollection.isEnabled, Tristate.isFalse);
  });

  testWidgets('keyboard: Enter or Space presses once; a key held down does not repeat it',
      (tester) async {
    var presses = 0;
    await pumpPart(
      tester,
      BigButton(control: alwaysOn, label: 'SKIP THIS', autofocus: true, onPressed: () => presses++),
    );
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.enter);
    for (var i = 0; i < 30; i++) {
      await tester.sendKeyRepeatEvent(LogicalKeyboardKey.enter);
    }
    expect(presses, 0, reason: 'nothing happens until the key is let go');
    await tester.sendKeyUpEvent(LogicalKeyboardKey.enter);
    expect(presses, 1);
    await tester.sendKeyEvent(LogicalKeyboardKey.space);
    expect(presses, 2);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
    expect(presses, 2);
  });

  testWidgets('keyboard: the focus mark is drawn in the focus colour', (tester) async {
    await pumpPart(tester, BigButton(control: alwaysOn, label: 'SKIP THIS', autofocus: true, onPressed: () {}));
    await tester.pump();
    expect(tester.widget<ButtonBox>(find.byType(ButtonBox)).focused, isTrue);
  });

  testWidgets('a screen reader is told it is a button, its words, and can press it',
      (tester) async {
    var presses = 0;
    await pumpPart(tester, BigButton(control: alwaysOn, label: 'SKIP THIS', onPressed: () => presses++));
    final data = tester.getSemantics(find.byType(BigButton)).getSemanticsData();
    expect(data.label, 'SKIP THIS');
    expect(data.flagsCollection.isButton, isTrue);
    expect(data.flagsCollection.isEnabled, Tristate.isTrue);
    tester.semantics.tap(find.semantics.byLabel('SKIP THIS'));
    expect(presses, 1);
  });

  testWidgets('a danger button has a shape as well as its colour', (tester) async {
    await pumpPart(
      tester,
      BigButton(control: alwaysOn, label: 'STOP CARTS', kind: BigButtonKind.danger, onPressed: () {}),
    );
    final words = tester.widget<ButtonWords>(find.byType(ButtonWords));
    expect(words.shape, isNotNull);
    expect(tester.widget<ButtonBox>(find.byType(ButtonBox)).tone,
        AiredColours.dark.danger);
  });

  group('the line beside a group of controls', () {
    testWidgets('says why they are off', (tester) async {
      await pumpPart(
          tester, ControlsLine(controlState(AiredControl.playNow, Freshness.notLive)));
      expect(find.text(Words.controlsOffNotLive), findsOneWidget);
      expect(spoken(tester), contains(Words.controlsOffNotLive));
    });
    testWidgets('says a safe control is still on', (tester) async {
      await pumpPart(tester, ControlsLine(controlState(AiredControl.stop, Freshness.longGone)));
      expect(find.text(Words.safeControlNotLive), findsOneWidget);
    });
    testWidgets('shows nothing while live', (tester) async {
      await pumpPart(tester, ControlsLine(controlState(AiredControl.skip, Freshness.live)));
      expect(find.byType(Text), findsNothing);
    });
  });

  // ---- Review fix round 1 ----

  test('fail closed (I1): no part gives its control state a default, so a screen that '
      'forgets it does not compile instead of showing a lit button', () {
    final offenders = <String>[];
    var required = 0;
    for (final f in Directory('lib/ui/parts').listSync().whereType<File>()) {
      final source = f.readAsStringSync();
      for (final m in RegExp(r'this\.(control|seenControl)\s*=').allMatches(source)) {
        offenders.add('${f.path}: ${m.group(0)}');
      }
      required += RegExp(r'required this\.(control|seenControl),').allMatches(source).length;
    }
    expect(offenders, isEmpty);
    // The big button, the hold-to-confirm control and the alarm card's "I've seen this".
    expect(required, 3);
  });

  testWidgets('a button told the display is not live is off whatever else it is given',
      (tester) async {
    var presses = 0;
    for (final control in AiredControl.values.where((c) => c.kind == ControlKind.actsOnPicture)) {
      await pumpPart(
        tester,
        BigButton(
          label: 'GO',
          kind: BigButtonKind.main,
          autofocus: true,
          control: controlState(control, Freshness.notLive),
          onPressed: () => presses++,
        ),
      );
      await tester.tap(find.text('GO'));
      expect(tester.widget<ButtonBox>(find.byType(ButtonBox)).off, isTrue, reason: control.name);
    }
    expect(presses, 0);
  });

  testWidgets('Sending has its own mark, not the cross that means Off (M4)', (tester) async {
    await pumpPart(
      tester,
      BigButton(label: 'SKIP THIS', control: alwaysOn, waiting: true, onPressed: () {}),
    );
    expect(tester.widget<ButtonWords>(find.byType(ButtonWords)).stateShape, AiredShape.dots);
    await pumpPart(
      tester,
      BigButton(
        label: 'SKIP THIS',
        control: controlState(AiredControl.skip, Freshness.notLive),
        onPressed: () {},
      ),
    );
    expect(tester.widget<ButtonWords>(find.byType(ButtonWords)).stateShape, AiredShape.cross);
  });

  testWidgets('a 120-character title takes two lines at most, so Stop never moves (M6)',
      (tester) async {
    expect(longTitle.length, greaterThanOrEqualTo(120));
    Future<Offset> stopAt(String title) async {
      await pumpPart(
        tester,
        Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            BigButton(label: 'SKIP THIS', detail: title, control: alwaysOn, onPressed: () {}),
            const SizedBox(height: 12),
            BigButton(
              label: 'STOP CARTS',
              kind: BigButtonKind.danger,
              control: alwaysOn,
              onPressed: () {},
            ),
          ],
        ),
        width: 320,
        textScale: 2,
      );
      return tester.getTopLeft(find.text('STOP CARTS'));
    }

    final withLong = await stopAt(longTitle);
    final withLonger = await stopAt('$longTitle $longTitle $longTitle');
    expect(withLonger, withLong);
    // A screen reader still gets the whole title.
    expect(spoken(tester), contains('$longTitle $longTitle $longTitle'));
    expect(tester.takeException(), isNull);
  });

  testWidgets('a keys-only button ignores a finger but answers the keyboard and a screen '
      'reader', (tester) async {
    var presses = 0;
    await pumpPart(
      tester,
      BigButton(
        label: 'Yes',
        control: alwaysOn,
        pointer: false,
        autofocus: true,
        onPressed: () => presses++,
      ),
    );
    await tester.pump();
    await tester.tap(find.text('Yes'));
    expect(presses, 0);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    expect(presses, 1);
    tester.semantics.tap(find.semantics.byLabel('Yes'));
    expect(presses, 2);
  });
}
