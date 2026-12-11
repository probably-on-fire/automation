import 'dart:async';

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/hold_to_confirm.dart';
import 'package:aired_app/ui/parts/shape_mark.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/rendering.dart';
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
    AiredControl control = AiredControl.stop,
    Freshness level = Freshness.live,
    bool waiting = false,
    String label = 'STOP',
    Object action = AiredControl.stop,
    VoidCallback? onConfirmed,
  }) =>
      HoldToConfirmButton(
        label: label,
        sentence: sentence,
        action: action,
        control: control,
        level: level,
        waiting: waiting,
        clock: clock,
        onConfirmed: onConfirmed ?? () => fired++,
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
      await pumpPart(tester, stop(control: AiredControl.stop, level: level));
      expect(find.text(Words.safeControlNotLive), findsOneWidget);
      expect(spoken(tester), contains(Words.safeControlNotLive));
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 1000);
      await g.up();
      expect(fired, 1);
    });

    testWidgets('not live (${level.name}): a hold that acts on the picture is inert',
        (tester) async {
      await pumpPart(tester, stop(control: AiredControl.liveOn, level: level));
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
        tester, stop(control: AiredControl.stop, level: Freshness.signedOut));
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 2000);
    await g.up();
    expect(fired, 0);
  });

  testWidgets('the display stops being live during a hold: nothing is sent, then or later',
      (tester) async {
    await pumpPart(tester, stop(control: AiredControl.liveOn, level: Freshness.live));
    final g = await tester.startGesture(tester.getCenter(box()));
    await wait(tester, 600);
    await pumpPart(tester, stop(control: AiredControl.liveOn, level: Freshness.notLive));
    expect(find.text(Words.notSentNotLive), findsOneWidget);
    await wait(tester, 2000);
    // Live again with the finger still down: the old hold is not picked up.
    await pumpPart(tester, stop(control: AiredControl.liveOn, level: Freshness.live));
    await wait(tester, 2000);
    await g.up();
    await tester.pump();
    expect(fired, 0);
  });

  testWidgets('the display stops being live while the question is open: it closes unsent',
      (tester) async {
    await pumpPart(tester, stop(control: AiredControl.liveOn, level: Freshness.live));
    tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
    await tester.pump();
    expect(find.text(Words.holdYes('STOP')), findsOneWidget);
    await pumpPart(tester, stop(control: AiredControl.liveOn, level: Freshness.notLive));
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

  // ---- Review fix round 1 ----

  group('the button changes under the finger (I3)', () {
    testWidgets('another action in the same place: the hold is dropped, neither fires',
        (tester) async {
      var live = 0;
      var back = 0;
      await pumpPart(
        tester,
        stop(label: 'HOLD TO GO LIVE', action: AiredControl.liveOn, onConfirmed: () => live++),
      );
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 700);
      // The talent is put on air by the board; the same slot becomes the way back.
      await pumpPart(
        tester,
        stop(
          label: 'HOLD: BACK TO THE STATION',
          action: AiredControl.endRemote,
          onConfirmed: () => back++,
        ),
      );
      expect(find.text(Words.holdChanged), findsOneWidget);
      expect(progress(tester), 0);
      await wait(tester, 3000);
      await g.up();
      await wait(tester, 100);
      expect(live, 0);
      expect(back, 0);
    });

    testWidgets('only the action changes (same words): still dropped', (tester) async {
      var other = 0;
      await pumpPart(tester, stop());
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 700);
      await pumpPart(tester, stop(action: 'another stop', onConfirmed: () => other++));
      await wait(tester, 3000);
      await g.up();
      expect(fired, 0);
      expect(other, 0);
    });

    testWidgets('only the label changes: still dropped', (tester) async {
      await pumpPart(tester, stop());
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 700);
      await pumpPart(tester, stop(label: 'STOP NOW'));
      await wait(tester, 3000);
      await g.up();
      expect(fired, 0);
    });

    testWidgets('a rebuild with a new closure for the same action does not disturb a hold, '
        'and what fires is the callback from when the finger went down', (tester) async {
      var first = 0;
      var second = 0;
      await pumpPart(tester, stop(onConfirmed: () => first++));
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 500);
      await pumpPart(tester, stop(onConfirmed: () => second++));
      await wait(tester, 500);
      await g.up();
      expect(first, 1);
      expect(second, 0);
    });

    testWidgets('an open question closes when the action changes, and Yes is gone',
        (tester) async {
      await pumpPart(tester, stop());
      tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
      await tester.pump();
      await pumpPart(tester, stop(label: 'HOLD: BACK TO THE STATION', action: 'back'));
      expect(find.text(Words.holdYes('STOP')), findsNothing);
      expect(find.textContaining('are you sure'), findsNothing);
      expect(find.text(Words.holdChanged), findsOneWidget);
      expect(fired, 0);
    });

    testWidgets('it starts waiting during a hold: dropped', (tester) async {
      await pumpPart(tester, stop());
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 700);
      await pumpPart(tester, stop(waiting: true));
      await wait(tester, 1000);
      await pumpPart(tester, stop());
      await wait(tester, 2000);
      await g.up();
      expect(fired, 0);
    });
  });

  group('the app is no longer in front (I4)', () {
    for (final state in [
      AppLifecycleState.inactive,
      AppLifecycleState.hidden,
      AppLifecycleState.paused,
    ]) {
      testWidgets('the app or window goes ${state.name} mid-hold: nothing fires, then or '
          'when it comes back', (tester) async {
        addTearDown(
            () => tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed));
        await pumpPart(tester, stop());
        final g = await tester.startGesture(tester.getCenter(box()));
        await wait(tester, 600);
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
        if (state != AppLifecycleState.inactive) {
          tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
        }
        if (state == AppLifecycleState.paused) {
          tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
        }
        await wait(tester, 2000);
        expect(fired, 0);
        expect(find.text(Words.holdAway), findsOneWidget);
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
        // The up was never delivered; the finger is "still down" as far as Flutter knows.
        await wait(tester, 3000);
        expect(fired, 0);
        await g.up();
        await wait(tester, 100);
        expect(fired, 0);
      });
    }

    testWidgets('a hold cannot start while the app is not in front', (tester) async {
      addTearDown(
          () => tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed));
      await pumpPart(tester, stop());
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 2000);
      await g.up();
      expect(fired, 0);
    });

    testWidgets('the app goes away while the question is open: it closes', (tester) async {
      addTearDown(
          () => tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed));
      await pumpPart(tester, stop());
      tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
      await tester.pump();
      expect(find.text(Words.holdYes('STOP')), findsOneWidget);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      expect(find.text(Words.holdYes('STOP')), findsNothing);
      expect(fired, 0);
    });

    testWidgets('the button leaves the screen mid-hold: nothing fires', (tester) async {
      await pumpPart(tester, stop());
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 700);
      await pumpPart(tester, const SizedBox());
      await wait(tester, 2000);
      await g.up();
      expect(fired, 0);
    });

    testWidgets('another screen is put over it mid-hold: nothing fires, then or after',
        (tester) async {
      final nav = GlobalKey<NavigatorState>();
      await tester.binding.setSurfaceSize(const Size(480, 800));
      addTearDown(() => tester.binding.setSurfaceSize(null));
      await tester.pumpWidget(
        WidgetsApp(
          navigatorKey: nav,
          color: const Color(0xFF000000),
          pageRouteBuilder: <T>(RouteSettings settings, WidgetBuilder builder) =>
              PageRouteBuilder<T>(settings: settings, pageBuilder: (c, _, _) => builder(c)),
          home: AiredTheme(look: AiredLook.of(AiredLookKind.dark), child: stop()),
        ),
      );
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 600);
      unawaited(
        nav.currentState!.push(
          PageRouteBuilder<void>(
            opaque: false,
            pageBuilder: (_, _, _) => const SizedBox(),
          ),
        ),
      );
      await wait(tester, 2000);
      expect(fired, 0);
      nav.currentState!.pop();
      await wait(tester, 2000);
      await g.up();
      await wait(tester, 100);
      expect(fired, 0);
    });
  });

  group('fingers and palms (I5, in the widget)', () {
    testWidgets('a palm left resting: no new finger can start a hold until all are up',
        (tester) async {
      await pumpPart(tester, stop());
      final centre = tester.getCenter(box());
      final a = await tester.startGesture(centre, pointer: 1);
      await wait(tester, 300);
      final palm = await tester.startGesture(centre + const Offset(20, 0), pointer: 2);
      await a.up();
      await wait(tester, 100);
      final c = await tester.startGesture(centre, pointer: 3);
      await wait(tester, 3000);
      expect(fired, 0);
      expect(progress(tester), 0);
      await c.up();
      await palm.up();
      await wait(tester, 100);
      // Every finger is up: a clean hold works again.
      final d = await tester.startGesture(centre, pointer: 4);
      await wait(tester, 1000);
      await d.up();
      expect(fired, 1);
    });
  });

  group('the question for keyboards and screen readers (I2)', () {
    Future<void> ask(WidgetTester tester) async {
      await focusIt(tester);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      await tester.pump();
      expect(find.text(Words.holdYes('STOP')), findsOneWidget);
    }

    testWidgets('it closes by itself after 5 seconds, with nothing done', (tester) async {
      await pumpPart(tester, stop());
      await ask(tester);
      await wait(tester, 4900);
      expect(find.text(Words.holdYes('STOP')), findsOneWidget);
      await wait(tester, 200);
      expect(find.text(Words.holdYes('STOP')), findsNothing);
      expect(find.text(Words.holdAskExpired), findsOneWidget);
      expect(fired, 0);
    });

    testWidgets('a finger or the mouse on Yes does nothing, however it presses',
        (tester) async {
      await pumpPart(tester, stop());
      await ask(tester);
      final yes = find.text(Words.holdYes('STOP'));
      await tester.tap(yes);
      await tester.pump();
      expect(fired, 0);
      expect(find.text(Words.holdYesNeedsHold), findsOneWidget);
      await tester.tap(yes);
      await tester.tap(yes);
      final g = await tester.startGesture(tester.getCenter(yes));
      await wait(tester, 1500);
      await g.up();
      await tester.pump();
      expect(fired, 0);
    });

    testWidgets('with the question open, a finger must still do the full hold on the button',
        (tester) async {
      await pumpPart(tester, stop());
      await ask(tester);
      await tester.tap(box());
      await wait(tester, 100);
      expect(fired, 0);
      final g = await tester.startGesture(tester.getCenter(box()));
      await wait(tester, 1000);
      await g.up();
      await tester.pump();
      expect(fired, 1);
      expect(find.text(Words.holdYes('STOP')), findsNothing, reason: 'the question is done');
    });

    testWidgets('it closes when the focus leaves No and Yes', (tester) async {
      var other = 0;
      await pumpPart(
        tester,
        Column(
          children: [
            stop(),
            BigButton.local(label: 'SKIP THIS',  onPressed: () => other++),
          ],
        ),
      );
      await ask(tester);
      // No, then Yes, then out of the question to the next control.
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pump();
      expect(find.text(Words.holdYes('STOP')), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pump();
      await tester.pump();
      expect(find.text(Words.holdYes('STOP')), findsNothing);
      expect(find.text(Words.holdAskClosed), findsOneWidget);
      expect(fired, 0);
    });

    testWidgets('it closes when the staleness state changes, even for a control that stays on',
        (tester) async {
      await pumpPart(tester, stop(control: AiredControl.stop, level: Freshness.live));
      await ask(tester);
      await pumpPart(tester, stop(control: AiredControl.stop, level: Freshness.notLive));
      expect(find.text(Words.holdYes('STOP')), findsNothing);
      expect(find.text(Words.holdAskClosed), findsOneWidget);
      expect(fired, 0);
    });

    testWidgets('a screen reader hears what will happen with the question', (tester) async {
      await pumpPart(tester, stop());
      await ask(tester);
      final data = tester.getSemantics(find.text(Words.holdAsk('STOP'))).getSemanticsData();
      expect(data.label, Words.holdAskSpoken('STOP', sentence));
      expect(data.label, contains('SILENT'));
      expect(data.flagsCollection.isLiveRegion, isTrue);
    });

    testWidgets('Yes by keyboard still works within the time, once', (tester) async {
      await pumpPart(tester, stop());
      await ask(tester);
      await wait(tester, 3000);
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pump();
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      expect(fired, 1);
      await wait(tester, 6000);
      expect(fired, 1);
    });
  });

  testWidgets('Sending has its own mark, not the cross that means Off (M4)', (tester) async {
    await pumpPart(tester, stop(waiting: true));
    expect(tester.widget<ButtonWords>(find.byType(ButtonWords)).stateShape, AiredShape.dots);
    await pumpPart(tester, stop(control: AiredControl.liveOn, level: Freshness.notLive));
    expect(tester.widget<ButtonWords>(find.byType(ButtonWords)).stateShape, AiredShape.cross);
  });

  // ---- Review fix round 2 ----

  group('a lost finger never jams the button (N1)', () {
    Future<void> cleanHold(WidgetTester tester, int pointer) async {
      final g = await tester.startGesture(tester.getCenter(box()), pointer: pointer);
      await wait(tester, 1000);
      await g.up();
      await wait(tester, 50);
    }

    testWidgets('down, the window loses focus, the lift is never delivered, the window '
        'comes back: a new hold completes', (tester) async {
      addTearDown(
          () => tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed));
      await pumpPart(tester, stop());
      await tester.startGesture(tester.getCenter(box()), pointer: 1); // never lifted
      await wait(tester, 400);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await wait(tester, 500);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await wait(tester, 100);
      expect(fired, 0);
      await cleanHold(tester, 2);
      expect(fired, 1);
    });

    testWidgets('a lift lost with nothing else to show for it: the finger is forgotten '
        'after three hold-times, and a new hold completes', (tester) async {
      await pumpPart(tester, stop());
      await tester.startGesture(tester.getCenter(box()), pointer: 1); // never lifted
      await wait(tester, 1000);
      expect(fired, 1);
      // Too soon: the first finger still counts, so a second one is refused.
      await wait(tester, 500);
      await cleanHold(tester, 2);
      expect(fired, 1);
      // Three seconds with nothing heard from either lost finger.
      await wait(tester, 3000);
      await cleanHold(tester, 3);
      expect(fired, 2);
    });

    testWidgets('a finger that is still moving is not forgotten', (tester) async {
      await pumpPart(tester, stop());
      final centre = tester.getCenter(box());
      final palm = await tester.startGesture(centre + const Offset(30, 0), pointer: 1);
      await wait(tester, 1000);
      expect(fired, 1, reason: 'the first finger is a hold like any other');
      for (var i = 0; i < 8; i++) {
        await wait(tester, 500);
        await palm.moveBy(Offset(i.isEven ? 1 : -1, 0));
      }
      await cleanHold(tester, 2);
      expect(fired, 1, reason: 'a resting, moving palm still blocks a second finger');
      await palm.up();
    });

    testWidgets('a touch the system cancels takes every remembered finger with it',
        (tester) async {
      await pumpPart(tester, stop());
      final centre = tester.getCenter(box());
      await tester.startGesture(centre, pointer: 1); // never lifted
      await wait(tester, 200);
      final two = await tester.startGesture(centre, pointer: 2);
      await two.cancel();
      await wait(tester, 50);
      await cleanHold(tester, 3);
      expect(fired, 1);
    });

    testWidgets('leaving the screen and coming back forgets fingers too', (tester) async {
      final key = GlobalKey();
      await pumpPart(tester, KeyedSubtree(key: key, child: stop()));
      await tester.startGesture(tester.getCenter(box()), pointer: 1); // never lifted
      await wait(tester, 200);
      // Moved to another place in the tree: deactivated, then active again.
      await pumpPart(tester, Padding(padding: EdgeInsets.zero, child: KeyedSubtree(key: key, child: stop())));
      await wait(tester, 50);
      await cleanHold(tester, 2);
      expect(fired, 1);
    });
  });

  group('how long the question stays open (N2, N3)', () {
    Finder yes() => find.widgetWithText(BigButton, Words.holdYes('STOP'));
    void readerFocus(WidgetTester tester, Finder on) {
      tester.binding.renderViews.first.owner!.semanticsOwner!.performAction(
        tester.getSemantics(on).id,
        SemanticsAction.didGainAccessibilityFocus,
      );
    }

    testWidgets('keyboard: 5 seconds from the last key or focus move, not from the asking',
        (tester) async {
      await pumpPart(tester, stop());
      await focusIt(tester);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      await tester.pump();
      await wait(tester, 4000);
      await tester.sendKeyEvent(LogicalKeyboardKey.tab); // No -> Yes
      await tester.pump();
      await wait(tester, 4000);
      expect(yes(), findsOneWidget, reason: '8 s after asking, 4 s after the last key');
      await wait(tester, 1100);
      expect(yes(), findsNothing);
      expect(find.text(Words.holdAskExpired), findsOneWidget);
      expect(fired, 0);
    });

    testWidgets('screen reader: 20 seconds from its last move of focus, long enough to hear '
        'the question and reach Yes', (tester) async {
      await pumpPart(tester, stop());
      tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
      await tester.pump();
      await tester.pump();
      // Hears the question read out, then swipes on, slowly.
      await wait(tester, 12000);
      expect(yes(), findsOneWidget);
      readerFocus(tester, find.text(Words.holdAsk('STOP')));
      await wait(tester, 12000);
      readerFocus(tester, find.widgetWithText(BigButton, Words.no));
      await wait(tester, 12000);
      readerFocus(tester, yes());
      await wait(tester, 12000);
      expect(yes(), findsOneWidget, reason: '48 s after asking, 12 s after the last move');
      tester.semantics.tap(find.semantics.byLabel(Words.holdYes('STOP')));
      await tester.pump();
      expect(fired, 1);
    });

    testWidgets('screen reader: it still closes 20 seconds after the last move',
        (tester) async {
      await pumpPart(tester, stop());
      tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
      await tester.pump();
      await tester.pump();
      await wait(tester, 19000);
      expect(yes(), findsOneWidget);
      await wait(tester, 1100);
      expect(yes(), findsNothing);
      expect(find.text(Words.holdAskExpired), findsOneWidget);
      expect(fired, 0);
    });

    testWidgets('Yes checks the time itself: with the ticker not running, a late Yes is '
        'refused (N3)', (tester) async {
      await pumpPart(tester, TickerMode(enabled: false, child: stop()));
      await focusIt(tester);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      await tester.pump();
      // Nothing ticks, so nothing closes the question; 6 seconds pass.
      clock.advanceMs(6000);
      await tester.pump(const Duration(seconds: 6));
      expect(yes(), findsOneWidget, reason: 'the ticker that would close it is not running');
      tester.semantics.tap(find.semantics.byLabel(Words.holdYes('STOP')));
      await tester.pump();
      expect(fired, 0);
      expect(find.text(Words.holdAskExpired), findsOneWidget);
      expect(yes(), findsNothing);
    });

    testWidgets('a late key inside an expired question does not bring it back to life',
        (tester) async {
      await pumpPart(tester, TickerMode(enabled: false, child: stop()));
      await focusIt(tester);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      await tester.pump();
      clock.advanceMs(6000);
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pump();
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pump();
      expect(fired, 0);
    });

    testWidgets('Yes shows no "click here" cursor, because a click does nothing (N7)',
        (tester) async {
      await pumpPart(tester, stop());
      tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
      await tester.pump();
      await tester.pump();
      MouseCursor cursorOf(Finder button) => tester
          .widget<MouseRegion>(find.descendant(of: button, matching: find.byType(MouseRegion)))
          .cursor;
      expect(cursorOf(yes()), SystemMouseCursors.basic);
      expect(cursorOf(find.widgetWithText(BigButton, Words.no)), SystemMouseCursors.click);
    });
  });
}
