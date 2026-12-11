import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/hold_to_confirm.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import '../core/fakes.dart';
import 'support.dart';

const String sentence = 'Stop the station? It will be SILENT until someone presses Back to log.';

void main() {
  late FakeClock clock;
  late int fired;

  setUp(() {
    clock = FakeClock();
    fired = 0;
  });

  Widget stop({
    ControlState control = const ControlState(enabled: true),
    bool waiting = false,
  }) =>
      HoldToConfirmButton(
        label: 'STOP',
        sentence: sentence,
        control: control,
        waiting: waiting,
        clock: clock,
        onConfirmed: () => fired++,
      );

  /// Moves the fake clock and the frames on together.
  Future<void> wait(WidgetTester tester, int ms) async {
    clock.advanceMs(ms);
    await tester.pump(Duration(milliseconds: ms));
  }

  Finder box() => find.byType(ButtonBox).first;

  /// Puts the keyboard focus on the hold button, as moving to it with Tab does.
  Future<void> focusIt(WidgetTester tester) async {
    Focus.of(tester.element(box())).requestFocus();
    await tester.pump();
    await tester.pump();
  }
  double progress(WidgetTester tester) => tester.widget<ButtonBox>(box()).fill;

  testWidgets('it says what will happen and how to use it', (tester) async {
    await pumpPart(tester, stop());
    expect(find.text('STOP'), findsOneWidget);
    expect(find.text(sentence), findsOneWidget);
    expect(find.text(Words.holdHint(1)), findsOneWidget);
  });

  testWidgets('a tap does nothing', (tester) async {
    await pumpPart(tester, stop());
    await tester.tap(box());
    await wait(tester, 2000);
    expect(fired, 0);
    expect(find.text(Words.holdLetGo), findsOneWidget);
  });

  testWidgets('a double tap does nothing', (tester) async {
    await pumpPart(tester, stop());
    await tester.tap(box());
    await wait(tester, 80);
    await tester.tap(box());
    await wait(tester, 2000);
    expect(fired, 0);
  });

  testWidgets('many quick taps adding up to more than a second do nothing', (tester) async {
    await pumpPart(tester, stop());
    for (var i = 0; i < 10; i++) {
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 300);
      await g.up();
      await wait(tester, 20);
    }
    expect(fired, 0);
  });

  testWidgets('held and let go early does nothing, and says so', (tester) async {
    await pumpPart(tester, stop());
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 900);
    expect(find.text(Words.holdKeepHolding), findsOneWidget);
    await g.up();
    await wait(tester, 2000);
    expect(fired, 0);
    expect(find.text(Words.holdLetGo), findsOneWidget);
    expect(progress(tester), 0);
  });

  testWidgets('the bar grows while it is held', (tester) async {
    await pumpPart(tester, stop());
    expect(progress(tester), 0);
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 250);
    expect(progress(tester), closeTo(0.25, 0.01));
    await wait(tester, 500);
    expect(progress(tester), closeTo(0.75, 0.01));
    await g.up();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('held for the full time fires exactly once, without waiting for the finger',
      (tester) async {
    await pumpPart(tester, stop());
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 999);
    expect(fired, 0);
    await wait(tester, 1);
    expect(fired, 1);
    await wait(tester, 3000);
    expect(fired, 1, reason: 'keeping the finger down does not fire again');
    await g.up();
    await wait(tester, 1000);
    expect(fired, 1, reason: 'lifting the finger does not fire again');
  });

  testWidgets('lifting exactly as the time is up fires once, not twice', (tester) async {
    await pumpPart(tester, stop());
    final g = await tester.startGesture(tester.getCenter(box()));
    clock.advanceMs(1000); // no frame has been drawn since the time ran out
    await g.up();
    await tester.pump();
    await wait(tester, 1000);
    expect(fired, 1);
  });

  testWidgets('a second hold is a second, separate confirmation', (tester) async {
    await pumpPart(tester, stop());
    for (var i = 0; i < 2; i++) {
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 1000);
      await g.up();
      await wait(tester, 100);
    }
    expect(fired, 2);
  });

  testWidgets('sliding off cancels, and sliding back does not bring it back', (tester) async {
    await pumpPart(tester, stop());
    final centre = tester.getCenter(box());
    final g = await tester.startGesture(centre);
    await wait(tester, 500);
    await g.moveTo(tester.getBottomRight(box()) + const Offset(30, 30));
    await tester.pump();
    expect(find.text(Words.holdCancelled), findsOneWidget);
    expect(progress(tester), 0);
    await g.moveTo(centre);
    await wait(tester, 2000);
    await g.up();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('moving a little inside the button does not cancel', (tester) async {
    await pumpPart(tester, stop());
    final centre = tester.getCenter(box());
    final g = await tester.startGesture(centre);
    await wait(tester, 500);
    await g.moveTo(centre + const Offset(6, -4));
    await wait(tester, 500);
    expect(fired, 1);
    await g.up();
  });

  testWidgets('a second finger or a palm cancels the whole hold', (tester) async {
    await pumpPart(tester, stop());
    final centre = tester.getCenter(box());
    final one = await tester.startGesture(centre, pointer: 1);
    await wait(tester, 400);
    final two = await tester.startGesture(centre + const Offset(10, 0), pointer: 2);
    await tester.pump();
    expect(find.text(Words.holdCancelled), findsOneWidget);
    await wait(tester, 2000);
    expect(fired, 0);
    await one.up();
    await wait(tester, 2000);
    expect(fired, 0, reason: 'the finger left behind does not start a hold');
    await two.up();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('a touch the system takes away never confirms', (tester) async {
    await pumpPart(tester, stop());
    final g = await tester.startGesture(tester.getCenter(box()));
    clock.advanceMs(1500);
    await g.cancel();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('a key held down (key repeat) never confirms', (tester) async {
    await pumpPart(tester, stop());
    await focusIt(tester);
    expect(tester.widget<ButtonBox>(box()).focused, isTrue);
    for (final key in [LogicalKeyboardKey.enter, LogicalKeyboardKey.space]) {
      await tester.sendKeyDownEvent(key);
      for (var i = 0; i < 40; i++) {
        await tester.sendKeyRepeatEvent(key);
        await wait(tester, 50);
      }
      expect(fired, 0);
      await tester.sendKeyUpEvent(key);
      await tester.pump();
      // Letting go only asks, with No in focus; the same key again answers No.
      expect(find.text(Words.holdAsk('STOP')), findsOneWidget);
      await tester.sendKeyDownEvent(key);
      for (var i = 0; i < 40; i++) {
        await tester.sendKeyRepeatEvent(key);
      }
      await tester.sendKeyUpEvent(key);
      await tester.pump();
      expect(find.text(Words.holdAsk('STOP')), findsNothing);
      expect(fired, 0);
    }
  });

  testWidgets('keyboard: press, move to Yes, press: three separate keys confirm once',
      (tester) async {
    await pumpPart(tester, stop());
    await focusIt(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pump();
    expect(find.text(Words.no), findsOneWidget);
    expect(find.text(Words.holdYes('STOP')), findsOneWidget);
    expect(fired, 0);
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pump();
    expect(fired, 1);
    expect(find.text(Words.holdYes('STOP')), findsNothing);
  });

  testWidgets('while the question is open the hold button itself does nothing',
      (tester) async {
    await pumpPart(tester, stop());
    tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
    await tester.pump();
    expect(find.text(Words.holdAsk('STOP')), findsOneWidget);
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 1500);
    await g.up();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('a screen reader hears what it is, how to use it, and can only be asked',
      (tester) async {
    await pumpPart(tester, stop());
    final data = tester.getSemantics(box()).getSemanticsData();
    expect(data.flagsCollection.isButton, isTrue);
    expect(data.label, contains('STOP'));
    expect(data.label, contains(Words.holdHint(1)));
    expect(data.hint, contains(sentence));
    expect(data.hint, contains(Words.holdWithoutAFinger));
    expect(data.hasAction(SemanticsAction.longPress), isFalse);

    tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
    await tester.pump();
    expect(fired, 0, reason: 'activating it only asks');
    expect(find.text(Words.holdAsk('STOP')), findsOneWidget);
    tester.semantics.tap(find.semantics.byLabel(Words.holdYes('STOP')));
    await tester.pump();
    expect(fired, 1);
  });

  testWidgets('what happened to a hold is announced (a live region)', (tester) async {
    await pumpPart(tester, stop());
    await tester.tap(box());
    await tester.pump();
    final data = tester.getSemantics(find.text(Words.holdLetGo)).getSemanticsData();
    expect(data.flagsCollection.isLiveRegion, isTrue);
  });

  for (final level in [Freshness.notLive, Freshness.longGone, Freshness.starting]) {
    testWidgets('not live (${level.name}): Stop stays on, says so, and still works',
        (tester) async {
      await pumpPart(tester, stop(control: controlState(AiredControl.stop, level)));
      expect(find.text(Words.safeControlNotLive), findsOneWidget);
      expect(spoken(tester), contains(Words.safeControlNotLive));
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 1000);
      await g.up();
      expect(fired, 1);
    });

    testWidgets('not live (${level.name}): a hold that acts on the picture is inert',
        (tester) async {
      await pumpPart(tester, stop(control: controlState(AiredControl.liveOn, level)));
      expect(find.text(Words.controlOff), findsOneWidget);
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 2000);
      await g.up();
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      expect(fired, 0);
      expect(find.text(Words.holdAsk('STOP')), findsNothing);
      final data = tester.getSemantics(box()).getSemanticsData();
      expect(data.flagsCollection.isEnabled, Tristate.isFalse);
      expect(data.hasAction(SemanticsAction.tap), isFalse);
    });
  }

  testWidgets('signed out: even Stop is inert', (tester) async {
    await pumpPart(
        tester, stop(control: controlState(AiredControl.stop, Freshness.signedOut)));
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 2000);
    await g.up();
    expect(fired, 0);
  });

  testWidgets('the display stops being live during a hold: nothing is sent, then or later',
      (tester) async {
    await pumpPart(tester, stop(control: controlState(AiredControl.liveOn, Freshness.live)));
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 600);
    await pumpPart(tester, stop(control: controlState(AiredControl.liveOn, Freshness.notLive)));
    expect(find.text(Words.notSentNotLive), findsOneWidget);
    await wait(tester, 2000);
    // Live again with the finger still down: the old hold is not picked up.
    await pumpPart(tester, stop(control: controlState(AiredControl.liveOn, Freshness.live)));
    await wait(tester, 2000);
    await g.up();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('the display stops being live while the question is open: it closes unsent',
      (tester) async {
    await pumpPart(tester, stop(control: controlState(AiredControl.liveOn, Freshness.live)));
    tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
    await tester.pump();
    expect(find.text(Words.holdYes('STOP')), findsOneWidget);
    await pumpPart(tester, stop(control: controlState(AiredControl.liveOn, Freshness.notLive)));
    expect(find.text(Words.holdYes('STOP')), findsNothing);
    expect(find.text(Words.notSentNotLive), findsOneWidget);
    expect(fired, 0);
  });

  testWidgets('waiting for Aired to answer: inert, and says Sending', (tester) async {
    await pumpPart(tester, stop(waiting: true));
    expect(find.text(Words.sending), findsOneWidget);
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 2000);
    await g.up();
    expect(fired, 0);
  });

  testWidgets('it is at least 64 points high and fills the width it is given', (tester) async {
    await pumpPart(tester, SizedBox(width: 300, child: stop()));
    final size = tester.getSize(box());
    expect(size.height, greaterThanOrEqualTo(64));
    expect(size.width, 300);
  });
}
