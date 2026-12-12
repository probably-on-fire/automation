// Fix round 1 of the board's review: the things that must hold whatever the window, the
// text size, the device's clock or the moment a connection comes back.

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/features/board/board_screen.dart';
import 'package:aired_app/features/board/board_view.dart';
import 'package:aired_app/features/board/board_words.dart';
import 'package:aired_app/features/board/screen_parts.dart';
import 'package:aired_app/ui/parts/countdown.dart';
import 'package:aired_app/ui/parts/level_meter.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  late PretendStation aired;

  setUp(() => aired = PretendStation());

  Future<void> show(
    WidgetTester tester, {
    PretendStation? station,
    Size size = const Size(1280, 800),
    double textScale = 1,
    bool phone = false,
  }) async {
    final s = station ?? aired;
    addTearDown(s.close);
    await pumpScreen(
      tester,
      BoardScreen(
        session: s.session,
        controller: s.controller,
        onOpenAlarms: () {},
        onOpenMenu: () {},
        onPairAgain: () {},
      ),
      size: size,
      textScale: textScale,
      phone: phone,
    );
  }

  Future<void> tap(WidgetTester tester, String label) async {
    await tester.tap(button(label).first);
    await tester.pump();
    await tester.pump();
  }

  Future<void> holdStop(WidgetTester tester, {int ms = 1100}) async {
    final g = await tester.startGesture(tester.getCenter(button(BoardWords.stop).first));
    for (var gone = 0; gone < ms; gone += 100) {
      aired.clock.advanceMs(100);
      await tester.pump(const Duration(milliseconds: 100));
    }
    await g.up();
    await tester.pump();
    await tester.pump();
  }

  List<String?> textsIn(WidgetTester tester, Type part) => tester
      .widgetList<Text>(find.descendant(of: find.byType(part), matching: find.byType(Text)))
      .map((t) => t.data)
      .toList();

  group('STOP and BACK TO LOG can never scroll away (I4, design 9.1)', () {
    for (final (name, size, scale, phone) in [
      ('a laptop, 1366 by 768', const Size(1366, 768), 1.0, false),
      ('a laptop in a browser with its bars, 1366 by 640', const Size(1366, 640), 1.0, false),
      ('a laptop, text at 200%', const Size(1366, 768), 2.0, false),
      ('a tablet upright, text at 200%', const Size(768, 1024), 2.0, false),
      ('a phone', const Size(360, 740), 1.0, true),
      ('a phone, text at 200%', const Size(320, 640), 2.0, true),
      ('a phone on its side', const Size(740, 360), 1.0, true),
    ]) {
      testWidgets('$name: both are on screen, whole, with nothing scrolled, in every state',
          (tester) async {
        await show(tester, size: size, textScale: scale, phone: phone);
        final screen = Offset.zero & size;

        void bothThere(String state, {String back = BoardWords.backToLog}) {
          expect(tester.takeException(), isNull, reason: state);
          // What is on air keeps at least three tenths of the height (N2).
          expect(
            tester.getSize(find.byKey(AiredPage.middleKey)).height,
            greaterThanOrEqualTo(size.height * 0.3 - 1),
            reason: '$state: the middle of the page',
          );
          for (final label in [BoardWords.stop, back]) {
            final box = button(label).first;
            expect(box, findsOneWidget, reason: '$state: $label');
            final rect = tester.getRect(box);
            expect(
              screen.contains(rect.topLeft) && screen.contains(rect.bottomRight - const Offset(1, 1)),
              isTrue,
              reason: '$state: $label is at $rect on a screen of $size',
            );
            // Nothing is in front of it: a press at its middle reaches it.
            expect(box.hitTestable(), findsOneWidget, reason: '$state: $label can be pressed');
            // The design's size for a control (design 15): 64 on studio layouts, 56 on
            // phones. Never drawn smaller.
            expect(rect.height, greaterThanOrEqualTo(phone ? 56 : 64),
                reason: '$state: $label height');
            expect(rect.width, greaterThanOrEqualTo(88), reason: '$state: $label width');
            // It is not inside anything that scrolls.
            expect(
              find.ancestor(of: box, matching: find.byType(Scrollable)),
              findsNothing,
              reason: '$state: $label is in something that scrolls',
            );
          }
        }

        await aired.start(tester);
        bothThere('starting');
        await aired.send(tester, statusBody('ws.status.on-air'));
        bothThere('on air', back: BoardWords.onTheLog);
        // A question open and an urgent alarm: the most the screen ever holds.
        await aired.send(tester, scenarioStatus('scenario.silent', 1));
        // (Asked through the controller: on a small screen SKIP THIS is further down the
        // part that scrolls.)
        aired.controller.askSkip();
        await tester.pump();
        expect(find.text(BoardWords.skipYes), findsOneWidget);
        bothThere('a question open', back: BoardWords.onTheLog);
        await aired.send(tester, scenarioStatus('scenario.silent', 2));
        bothThere('an urgent alarm', back: BoardWords.onTheLog);
        await aired.send(tester, statusBody('status.stopped'));
        bothThere('stopped');
        await aired.pass(tester, const Duration(seconds: 4));
        bothThere('not live');
        await aired.drop(tester);
        await aired.pass(tester, const Duration(seconds: 62));
        bothThere('long gone');
      });
    }

    for (final (name, size, scale, phone) in [
      ('the smallest phone, text at 200%', const Size(320, 640), 2.0, true),
      ('a phone on its side', const Size(740, 360), 1.0, true),
      ('a laptop', const Size(1366, 625), 1.0, false),
    ]) {
      testWidgets('$name: STOP is the very same size and place before, during and after a '
          'hold (N4)', (tester) async {
        // Aired is busy: the station is not stopped, so the same button comes back.
        aired.commandAnswers.add('commands.503-not-taken');
        await show(tester, size: size, textScale: scale, phone: phone);
        await aired.live(tester);
        Rect stop() => tester.getRect(button(BoardWords.stop).first);
        Rect back() => tester.getRect(button(BoardWords.onTheLog).first);
        final before = stop();
        final backBefore = back();

        // A hold let go early: nothing sent, a note appears under the button.
        var g = await tester.startGesture(before.center);
        for (var gone = 0; gone < 400; gone += 100) {
          aired.clock.advanceMs(100);
          await tester.pump(const Duration(milliseconds: 100));
          expect(stop(), before, reason: 'held for $gone ms');
        }
        expect(find.text(Words.holdKeepHolding), findsOneWidget);
        await g.up();
        await tester.pump();
        expect(aired.commands, isEmpty);
        expect(stop(), before, reason: 'after letting go early');
        expect(back(), backBefore);

        // A full hold, the finger a little off the middle and moving a little.
        g = await tester.startGesture(before.center + const Offset(0, 12));
        for (var gone = 0; gone < 1100; gone += 100) {
          aired.clock.advanceMs(100);
          await g.moveBy(Offset(0, gone.isEven ? 1 : -1));
          await tester.pump(const Duration(milliseconds: 100));
          if (aired.commands.isEmpty) expect(stop(), before, reason: 'held for $gone ms');
        }
        await g.up();
        await tester.pump();
        await tester.pump();
        expect(aired.commands.single['command'], 'stop'); // not shown
        await aired.send(tester, statusBody('ws.status.on-air'));
        expect(stop(), before, reason: 'after the hold');
        expect(back(), backBefore);
        expect(tester.takeException(), isNull);
      });
    }

    testWidgets('holding STOP in the fixed strip of a short window sends Stop', (tester) async {
      aired.commandAnswers.add('commands.stop');
      await show(tester, size: const Size(1366, 640));
      await aired.live(tester);
      await holdStop(tester);
      expect(aired.commands.single['command'], 'stop'); // not shown
    });
  });

  group('each control that makes the station safe says what Aired will be asked (I1)', () {
    testWidgets('not live: Stop and Back to log are on, each with its own line',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(aired.level, Freshness.notLive);
      expect(isOn(tester, BoardWords.stop), isTrue);
      expect(isOn(tester, BoardWords.backToLog), isTrue);
      expect(find.text(Words.safeControlNotLive), findsOneWidget);
      expect(find.text(Words.backToLogNotLive), findsOneWidget);
      expect(Words.backToLogNotLive, contains('go back to the log'));
      expect(Words.backToLogNotLive, isNot(contains('stop the station')));
    });

    testWidgets('long gone: the same', (tester) async {
      await show(tester);
      await aired.live(tester);
      await aired.drop(tester);
      await aired.pass(tester, const Duration(seconds: 62));
      expect(aired.level, Freshness.longGone);
      expect(isOn(tester, BoardWords.stop), isTrue);
      expect(isOn(tester, BoardWords.backToLog), isTrue);
      expect(find.text(Words.safeControlNotLive), findsOneWidget);
      expect(find.text(Words.backToLogNotLive), findsOneWidget);
    });

    testWidgets('starting: the same, and a held STOP is sent', (tester) async {
      aired.commandAnswers.add('commands.stop');
      await show(tester);
      await aired.start(tester);
      expect(aired.level, Freshness.starting);
      expect(isOn(tester, BoardWords.stop), isTrue);
      expect(isOn(tester, BoardWords.backToLog), isTrue);
      expect(find.text(Words.safeControlNotLive), findsOneWidget);
      expect(find.text(Words.backToLogNotLive), findsOneWidget);
      await holdStop(tester);
      expect(aired.commands.single['command'], 'stop'); // not shown
    });

    testWidgets('live: neither line is shown', (tester) async {
      await show(tester);
      await aired.live(tester);
      expect(find.text(Words.safeControlNotLive), findsNothing);
      expect(find.text(Words.backToLogNotLive), findsNothing);
    });
  });

  group('an open question dies with the interruption, not with the next redraw (I2)', () {
    testWidgets('hidden, shown, and live again before anything is drawn: the question '
        'cannot be answered and nothing is sent', (tester) async {
      await show(tester);
      await aired.live(tester);
      await tap(tester, BoardWords.skip);
      expect(find.text(BoardWords.skipYes), findsOneWidget);
      // All between two frames: the app is hidden, shown, connects and hears a live status.
      aired.session.suspended();
      aired.session.resumed();
      await tester.idle();
      aired.sockets.last.send(statusBody('ws.status.on-air'));
      await tester.idle();
      // The controller already holds a dead question, before any frame.
      expect(aired.controller.question?.closedLine, Words.notSentNotLive);
      await aired.controller.answerYes();
      await tester.pump();
      await tester.pump();
      expect(aired.level.isLive, isTrue, reason: 'the display is live again');
      expect(find.text(BoardWords.skipYes), findsNothing);
      expect(find.text(Words.notSentNotLive), findsWidgets);
      expect(aired.commands, isEmpty);
    });

    testWidgets('an interruption noticed while another screen is being built does not '
        'redraw the board in the middle of that build (N1)', (tester) async {
      addTearDown(aired.close);
      var interrupt = false;
      late StateSetter again;
      await pumpScreen(
        tester,
        Column(
          children: [
            Expanded(
              child: BoardScreen(
                session: aired.session,
                controller: aired.controller,
                onOpenAlarms: () {},
                onOpenMenu: () {},
                onPairAgain: () {},
              ),
            ),
            // Stands for another screen whose build is what notices the interruption.
            StatefulBuilder(
              builder: (context, setState) {
                again = setState;
                if (interrupt) {
                  interrupt = false;
                  aired.session.suspended();
                }
                return const SizedBox(height: 1);
              },
            ),
          ],
        ),
      );
      await aired.live(tester);
      await tap(tester, BoardWords.skip);
      expect(find.text(BoardWords.skipYes), findsOneWidget);
      again(() => interrupt = true);
      await tester.pump();
      expect(tester.takeException(), isNull);
      // Dead at once, whatever is drawn.
      expect(aired.controller.question?.closedLine, Words.notSentNotLive);
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.text(BoardWords.skipYes), findsNothing);
      expect(aired.commands, isEmpty);
    });

    testWidgets('the Play now list is closed the same way', (tester) async {
      await show(tester);
      await aired.live(tester);
      await tap(tester, BoardWords.playNow);
      expect(aired.controller.choosingPlayNow, isTrue);
      aired.session.suspended();
      aired.session.resumed();
      expect(aired.controller.choosingPlayNow, isFalse);
      await tester.pump();
      expect(aired.commands, isEmpty);
    });

    testWidgets('a Stop that may not have been done, then the app is hidden and shown: the '
        'next hold is a new request, not the old one again', (tester) async {
      aired.commandAnswers.addAll(['connection-fails', 'commands.stop']);
      await show(tester);
      await aired.live(tester);
      await holdStop(tester);
      await tester.pump();
      final first = aired.commands.single['request_id'];
      await tap(tester, Words.tryAgain);
      await tester.pump();
      expect(find.textContaining(BoardWords.confirmAgain(BoardWords.stop)), findsOneWidget);
      aired.session.suspended();
      aired.session.resumed();
      await tester.pump();
      await aired.send(tester, statusBody('ws.status.on-air'));
      // The offer to send the same request again is gone, and its sentence with it.
      expect(find.textContaining(BoardWords.confirmAgain(BoardWords.stop)), findsNothing);
      await holdStop(tester);
      await tester.pump();
      expect(aired.commands, hasLength(2));
      expect(aired.commands.last['request_id'], isNot(first));
    });
  });

  group('Try again (M1, M3)', () {
    testWidgets('while the question to send again is open, Try again is not offered a '
        'second time', (tester) async {
      aired.commandAnswers.add('connection-fails');
      await show(tester);
      await aired.live(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, BoardWords.skipYes);
      await tester.pump();
      expect(find.text(Words.tryAgain), findsOneWidget);
      await tap(tester, Words.tryAgain);
      await tester.pump();
      expect(find.text(BoardWords.sendAgain), findsOneWidget);
      expect(find.text(Words.tryAgain), findsNothing);
      expect(aired.commands, hasLength(1));
    });

    testWidgets('the "use STOP again now" sentence goes when the offer has run out',
        (tester) async {
      aired.commandAnswers.add('connection-fails');
      await show(tester);
      await aired.live(tester);
      await holdStop(tester);
      await tester.pump();
      await tap(tester, Words.tryAgain);
      await tester.pump();
      expect(find.textContaining(BoardWords.confirmAgain(BoardWords.stop)), findsOneWidget);
      for (var i = 0; i < 65 * 4; i++) {
        aired.clock.advanceMs(250);
        aired.sockets.last.send(statusBody('ws.status.on-air'));
        await tester.pump();
      }
      await tester.pump();
      expect(aired.level.isLive, isTrue);
      expect(find.textContaining(BoardWords.confirmAgain(BoardWords.stop)), findsNothing);
    });
  });

  group("time is the station's, never the device's (contract 7)", () {
    testWidgets('a device whose clock is hours wrong shows the same clock and the same '
        'countdown', (tester) async {
      Future<(List<String?>, List<String?>)> figures(Duration wrongBy) async {
        final station = PretendStation(deviceClockWrongBy: wrongBy);
        await show(tester, station: station);
        await station.live(tester);
        await station.pass(tester, const Duration(milliseconds: 750));
        await station.send(tester, statusBody('ws.status.on-air'));
        final got = (textsIn(tester, StationHeader), textsIn(tester, Countdown));
        await tester.pumpWidget(const SizedBox());
        return got;
      }

      final right = await figures(Duration.zero);
      final wrong = await figures(const Duration(hours: 3, minutes: 17));
      final behind = await figures(const Duration(days: -400));
      expect(right.$1, isNotEmpty);
      expect(right.$2, isNotEmpty);
      expect(right.$1.join(' '), contains('pm'), reason: 'the header shows a time of day');
      expect(wrong.toString(), right.toString());
      expect(behind.toString(), right.toString());
    });

    testWidgets('not live: the countdown stops and says "as of"; long gone: it is taken '
        'away, with the meter', (tester) async {
      await show(tester);
      await aired.live(tester);
      expect(tester.widget<Countdown>(find.byType(Countdown)).stoppedAsOf, isNull);
      await aired.pass(tester, const Duration(milliseconds: 3500));
      final stopped = tester.widget<Countdown>(find.byType(Countdown));
      expect(stopped.stoppedAsOf, contains('3:14:07 pm'));
      final figure = stopped.remaining;
      await aired.pass(tester, const Duration(seconds: 5));
      expect(tester.widget<Countdown>(find.byType(Countdown)).remaining, figure,
          reason: 'a stopped countdown does not go on counting');
      await aired.drop(tester);
      await aired.pass(tester, const Duration(seconds: 62));
      expect(aired.level, Freshness.longGone);
      expect(find.byType(Countdown), findsNothing);
      expect(find.byType(LevelMeter), findsNothing);
      expect(find.byType(ProgressBar), findsNothing);
    });
  });

  group('Play now offers only the part of the log on air (contract 9.2)', () {
    StationStatus withHardAt(String time) => StationStatus.fromJson(
          statusBody('ws.status.on-air', {
            'next_hard': {'time': time, 'in_ms': 60000},
          }),
          'test',
        );

    test('an item planned at or after the next timed item is not offered', () {
      final all = StationStatus.fromJson(statusBody('ws.status.on-air'), 'test');
      expect(all.next.length, greaterThanOrEqualTo(2));
      final second = all.next[1];
      // The timed item is exactly when the second coming item starts: only the first
      // coming item is before it.
      final choices = playNowChoices(withHardAt(second.started.text));
      expect(choices.map((i) => i.itemId), [all.next.first.itemId]);
      // The timed item is before everything coming: nothing can be played now.
      expect(playNowChoices(withHardAt(all.now!.started.text)), isEmpty);
    });
  });

  group('a title the app cannot draw (I6)', () {
    test('which titles the bundled font can draw', () {
      expect(fontCanDraw('Blue Sky Morning'), isTrue);
      expect(fontCanDraw('Señorita — Déjà Vu (№ 5) “live”'.replaceAll('№', 'No')), isTrue);
      expect(fontCanDraw('Очи чёрные'), isTrue);
      expect(fontCanDraw('Ζορμπάς'), isTrue);
      expect(fontCanDraw('上を向いて歩こう'), isFalse);
      expect(fontCanDraw('حبيبي'), isFalse);
      expect(fontCanDraw('Party 🎉'), isFalse);
    });

    testWidgets('the question names the item by its title as it is and by what it is and '
        'when it started', (tester) async {
      await show(tester);
      await aired.start(tester);
      final body = statusBody('ws.status.on-air');
      (body['now']! as Map<String, Object?>)['title'] = '上を向いて歩こう';
      await aired.send(tester, body);
      await tap(tester, BoardWords.skip);
      final now = StationStatus.fromJson(body, 'test').now!;
      final byTime = itemByTime(now, onAir: true);
      expect(byTime, startsWith('the song that started at '));
      expect(byTime, contains('pm'));
      expect(
        find.text(BoardWords.skipQuestion(BoardWords.quotedWithTime('上を向いて歩こう', byTime))),
        findsOneWidget,
      );
    });

    testWidgets('a title it can draw is asked about as before', (tester) async {
      await show(tester);
      await aired.live(tester);
      await tap(tester, BoardWords.skip);
      expect(find.text('Skip "Blue Sky Morning"?'), findsOneWidget);
    });

    testWidgets('the Play now list always gives what each item is and when it is planned',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      await tap(tester, BoardWords.playNow);
      final status = aired.session.connection.lastStatus!;
      for (final item in playNowChoices(status)) {
        expect(find.text(itemByTime(item, onAir: false)), findsOneWidget);
      }
    });
  });

  group('an old picture is never shown as the present (M5)', () {
    testWidgets('not live: the alarm button says when its count was right', (tester) async {
      await show(tester);
      await aired.start(tester);
      await aired.send(tester, scenarioStatus('scenario.silent', 2));
      expect(
        find.descendant(
          of: button(BoardWords.whatsWrong),
          matching: find.textContaining('as of'),
        ),
        findsNothing,
      );
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(
        find.descendant(
          of: button(BoardWords.whatsWrong),
          matching: find.textContaining('as of 3:14:28 pm'),
        ),
        findsOneWidget,
      );
    });
  });
}
