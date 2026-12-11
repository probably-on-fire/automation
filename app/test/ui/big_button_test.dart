import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/controls_off.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  testWidgets('one tap presses it once', (tester) async {
    var presses = 0;
    await pumpPart(tester, BigButton(label: 'SKIP THIS', onPressed: () => presses++));
    await tester.tap(find.text('SKIP THIS'));
    expect(presses, 1);
  });

  testWidgets('it is at least 64 points square, 56 on a phone, even with one letter',
      (tester) async {
    await pumpPart(tester, BigButton(label: 'X', onPressed: () {}));
    var size = tester.getSize(find.byType(ButtonBox));
    expect(size.width, greaterThanOrEqualTo(64));
    expect(size.height, greaterThanOrEqualTo(64));
    await pumpPart(tester, BigButton(label: 'X', onPressed: () {}), phone: true);
    size = tester.getSize(find.byType(ButtonBox));
    expect(size.width, greaterThanOrEqualTo(56));
    expect(size.height, greaterThanOrEqualTo(56));
  });

  testWidgets('it shows the item it acts on', (tester) async {
    await pumpPart(
      tester,
      BigButton(label: 'SKIP THIS', detail: 'Blue Sky Morning', onPressed: () {}),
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
      BigButton(label: 'SKIP THIS', waiting: true, onPressed: () => presses++),
    );
    await tester.tap(find.text('SKIP THIS'));
    expect(presses, 0);
    expect(find.text(Words.sending), findsOneWidget);
  });

  testWidgets('nothing to do: inert, with no extra word', (tester) async {
    await pumpPart(tester, const BigButton(label: 'On the log', onPressed: null));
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
      BigButton(label: 'SKIP THIS', autofocus: true, onPressed: () => presses++),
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
    await pumpPart(tester, BigButton(label: 'SKIP THIS', autofocus: true, onPressed: () {}));
    await tester.pump();
    expect(tester.widget<ButtonBox>(find.byType(ButtonBox)).focused, isTrue);
  });

  testWidgets('a screen reader is told it is a button, its words, and can press it',
      (tester) async {
    var presses = 0;
    await pumpPart(tester, BigButton(label: 'SKIP THIS', onPressed: () => presses++));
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
      BigButton(label: 'STOP CARTS', kind: BigButtonKind.danger, onPressed: () {}),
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
}
