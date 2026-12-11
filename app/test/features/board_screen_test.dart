// The board in Simple mode (design 8.1, 10, 11): every headline state of contract 6.2 and
// every staleness level of contract 8.2, driven by the contract's own example files through
// a pretend Aired. No network, no real waiting.

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/features/board/board_screen.dart';
import 'package:aired_app/features/board/board_words.dart';
import 'package:aired_app/features/board/screen_parts.dart';
import 'package:aired_app/ui/parts/alarm_card.dart';
import 'package:aired_app/ui/parts/countdown.dart';
import 'package:aired_app/ui/parts/summary_line.dart';
import 'package:aired_app/ui/parts/level_meter.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  late PretendStation aired;
  late int alarmsOpened;
  late int menuOpened;
  late int pairedAgain;

  setUp(() {
    aired = PretendStation();
    alarmsOpened = 0;
    menuOpened = 0;
    pairedAgain = 0;
  });

  Future<void> show(
    WidgetTester tester, {
    Size size = const Size(1280, 800),
    double textScale = 1,
    bool phone = false,
  }) async {
    addTearDown(aired.close);
    await pumpScreen(
      tester,
      BoardScreen(
        session: aired.session,
        controller: aired.controller,
        onOpenAlarms: () => alarmsOpened++,
        onOpenMenu: () => menuOpened++,
        onPairAgain: () => pairedAgain++,
      ),
      size: size,
      textScale: textScale,
      phone: phone,
    );
  }

  /// The four on-air controls, as (label, on?).
  Map<String, bool> controls(WidgetTester tester) => {
        for (final label in [BoardWords.skip, BoardWords.playNow, BoardWords.stop])
          label: isOn(tester, label),
        'back': isOn(
          tester,
          find.text(BoardWords.backToLog).evaluate().isEmpty
              ? BoardWords.onTheLog
              : BoardWords.backToLog,
        ),
      };

  group('every headline state (contract 6.2)', () {
    testWidgets('row 1, STARTING: nothing is known and no control can be pressed',
        (tester) async {
      await show(tester);
      await aired.live(tester, 'ws.status.starting');
      expect(aired.level, Freshness.starting);
      expect(find.textContaining(Words.starting), findsWidgets);
      expect(find.text('Blue Sky Morning'), findsNothing);
      expect(controls(tester), {
        BoardWords.skip: false,
        BoardWords.playNow: false,
        BoardWords.stop: true,
        'back': true,
      }, reason: 'the two that make things safe stay on (contract 8.4)');
      expect(isOn(tester, BoardWords.whatsWrong), isTrue, reason: 'it changes nothing on air');
    });

    testWidgets('rows 2 and 3, NOT PLAYING: says so, and never shows the item as on air',
        (tester) async {
      await show(tester);
      await aired.live(tester, 'status.not-playing');
      expect(find.text(BoardWords.headNotPlaying), findsOneWidget);
      expect(find.text(BoardWords.headOnAir), findsNothing);
      expect(isOn(tester, BoardWords.skip), isFalse);
      expect(isOn(tester, BoardWords.playNow), isFalse);
    });

    testWidgets('row 4, STOPPED: the band, Stop off, Back to log on', (tester) async {
      await show(tester);
      await aired.live(tester, 'status.stopped');
      expect(find.text(BoardWords.headStopped), findsOneWidget);
      expect(find.text(BoardWords.lineStopped), findsOneWidget);
      expect(find.text(Words.bandStopped), findsOneWidget);
      expect(controls(tester), {
        BoardWords.skip: false,
        BoardWords.playNow: false,
        BoardWords.stop: false,
        'back': true,
      });
      expect(find.text(BoardWords.alreadyStopped), findsOneWidget);
      expect(find.text(BoardWords.backToLog), findsOneWidget);
    });

    testWidgets('row 5, LIVE: the live source is named, the log item is not "on air"',
        (tester) async {
      await show(tester);
      await aired.live(tester, 'status.live');
      expect(find.text(BoardWords.headLive), findsWidgets);
      expect(find.text(BoardWords.headOnAir), findsNothing);
      expect(isOn(tester, BoardWords.skip), isFalse);
      expect(isOn(tester, BoardWords.stop), isTrue);
    });

    testWidgets('row 6, FALLBACK: says fallback audio is on air, with its alarm',
        (tester) async {
      await show(tester);
      await aired.live(tester, 'status.fallback');
      expect(find.text(BoardWords.headFallback), findsOneWidget);
      expect(find.text(BoardWords.lineFallback), findsOneWidget);
      expect(find.text(BoardWords.headOnAir), findsNothing);
      expect(find.byType(AlarmCard), findsWidgets);
      expect(isOn(tester, BoardWords.skip), isFalse,
          reason: 'Skip acts on `now` only when the headline is an on-air item');
      expect(isOn(tester, BoardWords.stop), isTrue);
    });

    testWidgets('row 6 after the switch, and row 7a SILENCE', (tester) async {
      await show(tester);
      await aired.live(tester, 'status.silence-switched');
      expect(find.text(BoardWords.headFallback), findsOneWidget);
      await aired.send(tester, statusBody('status.nothing-reaching-output'));
      expect(find.text(BoardWords.headSilence), findsOneWidget);
      expect(find.text(BoardWords.lineSilence), findsOneWidget);
      expect(find.text(BoardWords.headOnAir), findsNothing);
      expect(isOn(tester, BoardWords.skip), isFalse);
    });

    testWidgets('row 7, ON AIR: the item, its progress, next, countdown, level, controls',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      expect(find.text(BoardWords.headOnAir), findsOneWidget);
      expect(find.text('Blue Sky Morning'), findsWidgets);
      expect(find.text('The Harbour Lights'), findsOneWidget);
      expect(find.byType(ProgressBar), findsOneWidget);
      expect(find.text(BoardWords.next), findsOneWidget);
      expect(find.textContaining('Station ID'), findsWidgets);
      expect(find.byType(Countdown), findsOneWidget);
      expect(find.byType(LevelMeter), findsOneWidget);
      expect(find.text(Words.bandStopped), findsNothing);
      expect(controls(tester), {
        BoardWords.skip: true,
        BoardWords.playNow: true,
        BoardWords.stop: true,
        'back': false,
      });
      expect(find.text(BoardWords.onTheLog), findsOneWidget);
    });

    testWidgets('row 8, ON AIR with no item: "Nothing is on air", nothing to skip',
        (tester) async {
      await show(tester);
      await aired.start(tester);
      await aired.send(
        tester,
        statusBody('ws.status.on-air', {'now': null, 'next': <Object?>[], 'next_hard': null}),
      );
      expect(find.text(BoardWords.headOnAir), findsOneWidget);
      expect(find.text(BoardWords.lineNothing), findsOneWidget);
      expect(find.byType(ProgressBar), findsNothing);
      expect(isOn(tester, BoardWords.skip), isFalse);
      expect(isOn(tester, BoardWords.playNow), isFalse);
    });

    testWidgets('the full contract-2 status reads the same way', (tester) async {
      await show(tester);
      await aired.live(tester, 'status.v2.everything');
      expect(tester.takeException(), isNull);
      expect(find.byType(SummaryLine), findsOneWidget);
    });
  });

  group('the top line and the alarms (design 8.1, 11; contract 11)', () {
    testWidgets("the top line is Aired's own summary sentence", (tester) async {
      await show(tester);
      final status = statusBody('status.v2.everything');
      await aired.live(tester, 'status.v2.everything');
      final summary = (status['summary']! as Map<String, Object?>)['text']! as String;
      expect(find.text(summary), findsOneWidget);
    });

    testWidgets('with no summary from Aired, the fallback sentence of contract 11.1',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      expect(find.text(BoardWords.summaryNormal), findsOneWidget);
      expect(find.text(BoardWords.noAlarms), findsOneWidget);
    });

    testWidgets('an urgent alarm: its band above everything, its three sentences exactly as '
        'Aired wrote them, the red top line, and what to do under it', (tester) async {
      await show(tester);
      await aired.start(tester);
      final status = scenarioStatus('scenario.silent', 2);
      await aired.send(tester, status);
      final alarm = (status['alarms']! as List<Object?>).first! as Map<String, Object?>;
      expect(find.text(Words.bandUrgent(alarm['happened']! as String)), findsOneWidget);
      for (final part in ['happened', 'doing', 'todo']) {
        expect(find.textContaining(alarm[part]! as String), findsWidgets, reason: part);
      }
      expect(find.byType(AlarmCard), findsOneWidget);
      expect(find.text('OFF AIR — Fallback audio is on air'), findsOneWidget);
      expect(find.text('The log is at: Blue Sky Morning'), findsOneWidget);
      expect(find.byType(ProgressBar), findsNothing);
      expect(find.text('URGENT: 1'), findsWidgets);
      await tester.tap(button(BoardWords.whatsWrong).first);
      expect(alarmsOpened, 1);
      await tester.tap(find.text(BoardWords.menu));
      expect(menuOpened, 1);
    });

    testWidgets('the band and the alarm go when Aired clears the alarm', (tester) async {
      await show(tester);
      await aired.start(tester);
      await aired.send(tester, scenarioStatus('scenario.silent', 2));
      expect(find.byType(AlarmCard), findsOneWidget);
      await aired.send(tester, scenarioStatus('scenario.silent', 3));
      expect(find.byType(AlarmCard), findsNothing);
      expect(find.textContaining(Words.alarmUrgent), findsNothing);
      expect(find.text(BoardWords.summaryNormal), findsOneWidget);
    });
  });

  group('every staleness level (contract 8.2, design 8.0)', () {
    testWidgets('live: no band, everything moves, the mark says LIVE', (tester) async {
      await show(tester);
      await aired.live(tester);
      expect(aired.level, Freshness.live);
      expect(find.text(BoardWords.liveWord), findsOneWidget);
      expect(find.textContaining('NOT LIVE'), findsNothing);
      expect(find.text(Words.controlsOffNotLive), findsNothing);
    });

    testWidgets('slow: the mark says SLOW, the meter says (slow), the controls stay on',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      await aired.pass(tester, const Duration(milliseconds: 2000));
      expect(aired.level, Freshness.slow);
      expect(find.text(BoardWords.slowWord), findsOneWidget);
      expect(find.textContaining(Words.slowMeters), findsWidgets);
      expect(find.textContaining('NOT LIVE'), findsNothing);
      expect(isOn(tester, BoardWords.skip), isTrue);
      expect(isOn(tester, BoardWords.stop), isTrue);
    });

    testWidgets('not live: the band above everything, the picture greyed and headed '
        '"as of", Skip and Play now off with the line why, Stop and Back to log on',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(aired.level, Freshness.notLive);
      expect(find.text(BoardWords.notLiveWord), findsOneWidget);
      expect(find.textContaining('NOT LIVE — showing what was on air at 3:14:07 pm'),
          findsOneWidget);
      expect(find.textContaining(Words.losingThisScreen), findsWidgets);
      expect(find.textContaining('3:14:07 pm'), findsWidgets);
      expect(find.text(Words.controlsOffNotLive), findsWidgets);
      expect(controls(tester), {
        BoardWords.skip: false,
        BoardWords.playNow: false,
        BoardWords.stop: true,
        'back': true,
      });
      expect(find.text(BoardWords.backToLog), findsOneWidget,
          reason: 'the screen cannot know whether the station is stopped');
      // Nothing is shown as the present: the title is still there, but under "as of".
      expect(find.text('Blue Sky Morning'), findsWidgets);
      // The band is above the picture.
      final band = tester.getTopLeft(find.textContaining('NOT LIVE — showing')).dy;
      final picture = tester.getTopLeft(find.text(BoardWords.headOnAir)).dy;
      expect(band, lessThan(picture));
    });

    testWidgets('a dropped connection: not live at once; after a long time the reason and '
        'Try now, which tries at once', (tester) async {
      await show(tester);
      await aired.live(tester);
      await aired.drop(tester);
      expect(aired.level, Freshness.notLive);
      expect(isOn(tester, BoardWords.skip), isFalse);
      await aired.pass(tester, const Duration(seconds: 61));
      expect(aired.level, Freshness.longGone);
      expect(find.text(Words.tryNow), findsOneWidget);
      expect(aired.session.connection.freshness.reason, isNotNull);
      final before = aired.sockets.length;
      aired.reachable = true;
      await tester.tap(find.text(Words.tryNow));
      await tester.pump();
      expect(aired.sockets, hasLength(before + 1));
      await aired.send(tester, statusBody('ws.status.on-air'));
      expect(aired.level, Freshness.live);
      expect(find.textContaining('NOT LIVE'), findsNothing);
      expect(isOn(tester, BoardWords.skip), isTrue);
    });

    testWidgets('long gone: the moving things are taken away', (tester) async {
      await show(tester);
      await aired.live(tester);
      await aired.drop(tester);
      await aired.pass(tester, const Duration(seconds: 61));
      expect(aired.level, Freshness.longGone);
      expect(find.byType(LevelMeter), findsNothing);
      expect(find.byType(Countdown), findsNothing);
      expect(find.textContaining('NOT LIVE'), findsWidgets);
      expect(isOn(tester, BoardWords.skip), isFalse);
      expect(isOn(tester, BoardWords.stop), isTrue);
    });

    testWidgets('starting: "Aired is starting…", before any status at all', (tester) async {
      await show(tester);
      await aired.start(tester);
      expect(aired.level, Freshness.starting);
      expect(find.textContaining(Words.starting), findsWidgets);
      expect(find.text(BoardWords.notLiveWord), findsOneWidget);
      expect(isOn(tester, BoardWords.skip), isFalse);
    });

    testWidgets('signed out: the whole screen says so and offers Pair again; no controls',
        (tester) async {
      await show(tester);
      await aired.live(tester);
      aired.session.connection.signedOut();
      await tester.pump();
      await tester.pump();
      expect(aired.level, Freshness.signedOut);
      expect(find.text(Words.signedOut('WXYZ-FM')), findsOneWidget);
      expect(find.text(BoardWords.skip), findsNothing);
      expect(find.text(BoardWords.stop), findsNothing);
      expect(find.text(BoardWords.backToLog), findsNothing);
      await tester.tap(find.text(Words.pairAgain));
      expect(pairedAgain, 1);
    });

    testWidgets('an old picture never shows STOPPED or an alarm band as the present',
        (tester) async {
      await show(tester);
      await aired.start(tester);
      await aired.send(tester, scenarioStatus('scenario.silent', 2));
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(aired.level, Freshness.notLive);
      expect(find.text(Words.bandUrgent('The programme was silent for 20 seconds.')),
          findsNothing);
      expect(find.textContaining('NOT LIVE — showing'), findsOneWidget);
    });
  });

  group('sizes (design 15)', () {
    for (final (name, size, scale, phone) in [
      ('a phone, text at 200%', const Size(320, 640), 2.0, true),
      ('a phone', const Size(360, 740), 1.0, true),
      ('a tablet upright', const Size(768, 1024), 1.3, false),
      ('a wide studio screen', const Size(1920, 1080), 1.0, false),
    ]) {
      testWidgets('nothing overflows on $name', (tester) async {
        await show(tester, size: size, textScale: scale, phone: phone);
        await aired.start(tester);
        await aired.send(tester, scenarioStatus('scenario.silent', 2));
        expect(tester.takeException(), isNull);
        await aired.send(tester, statusBody('status.stopped'));
        expect(tester.takeException(), isNull);
        await aired.pass(tester, const Duration(seconds: 4));
        expect(tester.takeException(), isNull);
      });
    }
  });
}
