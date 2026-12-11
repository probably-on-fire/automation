// The alarms screen (design 8.7) and the what-aired list (design 8.6), as far as the routes
// that exist carry them, against the contract's example files.

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/features/aired/aired_rows.dart';
import 'package:aired_app/features/aired/aired_screen.dart';
import 'package:aired_app/features/alarms/alarms_screen.dart';
import 'package:aired_app/features/board/board_words.dart';
import 'package:aired_app/ui/parts/alarm_card.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  late PretendStation aired;
  late int back;
  late int pairedAgain;

  setUp(() {
    aired = PretendStation();
    back = 0;
    pairedAgain = 0;
  });

  Future<void> show(WidgetTester tester, Widget screen, {Size? size, double scale = 1}) async {
    addTearDown(aired.close);
    await pumpScreen(tester, screen, size: size ?? const Size(1280, 800), textScale: scale);
  }

  Widget alarms() => AlarmsScreen(
        session: aired.session,
        onBack: () => back++,
        onPairAgain: () => pairedAgain++,
      );
  Widget whatAired() => AiredScreen(
        session: aired.session,
        onBack: () => back++,
        onPairAgain: () => pairedAgain++,
      );

  group('alarms', () {
    testWidgets('no alarms: says so, shows the last things that aired and the history',
        (tester) async {
      await show(tester, alarms());
      await aired.live(tester);
      await tester.pump();
      expect(find.text(BoardWords.alarmsNone), findsOneWidget);
      expect(find.text(BoardWords.lastAired), findsOneWidget);
      expect(find.textContaining('Harbour Town'), findsWidgets);
      expect(find.text(BoardWords.history), findsOneWidget);
      expect(
        find.textContaining('There is no log for this moment, so the engines have nothing'),
        findsOneWidget,
      );
      expect(find.textContaining(BoardWords.eventCleared), findsWidgets);
      await tester.tap(find.text(BoardWords.back));
      expect(back, 1);
    });

    testWidgets('each alarm in its three sentences, with Details; no buttons for routes '
        'that are not built', (tester) async {
      await show(tester, alarms());
      await aired.start(tester);
      final status = scenarioStatus('scenario.silent', 2);
      await aired.send(tester, status);
      await tester.pump();
      final alarm = (status['alarms']! as List<Object?>).first! as Map<String, Object?>;
      expect(find.byType(AlarmCard), findsOneWidget);
      for (final part in ['happened', 'doing', 'todo']) {
        expect(find.textContaining(alarm[part]! as String), findsWidgets, reason: part);
      }
      expect(find.text(Words.alarmSeenButton), findsNothing);
      expect(find.text(Words.alarmAskButton), findsNothing);
      expect(find.text(BoardWords.detailsKey('silence')), findsNothing);
      await tester.tap(find.text(Words.alarmDetailsButton));
      await tester.pump();
      expect(find.textContaining(BoardWords.detailsKey('silence')), findsOneWidget);
    });

    testWidgets('not live: the band, the alarms greyed as of a time, never "no alarms now"',
        (tester) async {
      await show(tester, alarms());
      await aired.live(tester);
      await tester.pump();
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(aired.level, Freshness.notLive);
      expect(find.textContaining('NOT LIVE'), findsWidgets);
      expect(find.text(BoardWords.alarmsNone), findsNothing);
      expect(find.text(BoardWords.alarmsNoneNotLive), findsOneWidget);
    });

    testWidgets('the history cannot be read: it says so and does not crash', (tester) async {
      aired.getAnswers['/alarms?history=1'] = 'connection-fails';
      await show(tester, alarms());
      await aired.live(tester);
      await tester.pump();
      expect(find.text(BoardWords.historyUnread), findsOneWidget);
    });

    testWidgets('signed out: the whole screen says so', (tester) async {
      await show(tester, alarms());
      await aired.live(tester);
      aired.session.connection.signedOut();
      await tester.pump();
      await tester.pump();
      expect(find.text(Words.signedOut('WXYZ-FM')), findsOneWidget);
      await tester.tap(find.text(Words.pairAgain));
      expect(pairedAgain, 1);
    });

    testWidgets('nothing overflows on a phone with text at 200%', (tester) async {
      await show(tester, alarms(), size: const Size(320, 640), scale: 2);
      await aired.start(tester);
      await aired.send(tester, scenarioStatus('scenario.silent', 2));
      await tester.pump();
      expect(tester.takeException(), isNull);
    });
  });

  group('what aired', () {
    testWidgets('newest first, each row with how it ended, gaps in words', (tester) async {
      await show(tester, whatAired());
      await aired.live(tester);
      await tester.pump();
      expect(find.text(BoardWords.airedFor('2026-12-11')), findsOneWidget);
      expect(find.textContaining('Harbour Town'), findsOneWidget);
      expect(find.textContaining('Acme Tyres'), findsOneWidget);
      expect(find.text(BoardWords.gapRow('no record kept')), findsOneWidget);
      final newest = tester.getTopLeft(find.textContaining('Harbour Town')).dy;
      final older = tester.getTopLeft(find.textContaining('Acme Tyres')).dy;
      expect(newest, lessThan(older));
      expect(aired.gets.where((p) => p.endsWith('/aired')), hasLength(1));
    });

    test('the log date is said in words', () {
      expect(BoardWords.airedFor('2026-12-11'), 'Log of 11 December 2026, newest first');
      expect(BoardWords.logDate('2026-01-05'), '5 January 2026');
      expect(BoardWords.logDate('something else'), 'something else');
    });

    testWidgets('a whole day of rows: only the rows on screen are built, and a status '
        'four times a second rebuilds none of them (I5)', (tester) async {
      final day = exampleBody('aired.get')! as Map<String, Object?>;
      final rows = day['rows']! as List<Object?>;
      aired.getBodies['/aired'] = {
        'date': day['date'],
        'rows': [for (var i = 0; i < 400; i++) ...rows],
      };
      await show(tester, whatAired());
      await aired.live(tester);
      await tester.pump();
      final total = rows.length * 400;
      final built = find.byType(AiredItemLine).evaluate().toList();
      expect(built, isNotEmpty);
      expect(built.length, lessThan(60), reason: 'of $total rows');
      // Live status keeps coming: the rows on screen are the very same ones, not rebuilt.
      final before = built.map((e) => e.widget).toList();
      for (var i = 0; i < 8; i++) {
        aired.clock.advanceMs(250);
        aired.sockets.last.send(statusBody('ws.status.on-air'));
        await tester.pump();
      }
      final after = find.byType(AiredItemLine).evaluate().map((e) => e.widget).toList();
      expect(after.length, before.length);
      for (var i = 0; i < after.length; i++) {
        expect(identical(after[i], before[i]), isTrue, reason: 'row $i was rebuilt');
      }
      // The header's clock still keeps time.
      expect(tester.takeException(), isNull);
      // And when the display stops being live, every row is greyed.
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(find.textContaining('as of'), findsWidgets);
    });

    testWidgets('Only problems hides what played in full', (tester) async {
      await show(tester, whatAired());
      await aired.live(tester);
      await tester.pump();
      final all = find.text(BoardWords.endedComplete).evaluate().length;
      expect(all, greaterThan(0));
      await tester.tap(find.text(BoardWords.airedOnlyProblems));
      await tester.pump();
      expect(find.text(BoardWords.endedComplete), findsNothing);
      expect(find.text(BoardWords.airedEverything), findsOneWidget);
    });

    testWidgets('no record for the day yet (404): says so plainly', (tester) async {
      aired.getAnswers['/aired'] = 'aired.get.404';
      await show(tester, whatAired());
      await aired.live(tester);
      await tester.pump();
      expect(find.text(BoardWords.airedNoRecord), findsOneWidget);
    });

    testWidgets('a live source in the record is read without a crash', (tester) async {
      aired.getAnswers['/aired'] = 'aired.get.live';
      await show(tester, whatAired());
      await aired.live(tester);
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.textContaining('LIVE'), findsWidgets);
    });

    testWidgets('it is read again every 15 seconds while live, and not while not live',
        (tester) async {
      await show(tester, whatAired());
      await aired.live(tester);
      await tester.pump();
      int reads() => aired.gets.where((p) => p.endsWith('/aired')).length;
      expect(reads(), 1);
      for (var i = 0; i < 15; i++) {
        aired.clock.advance(const Duration(seconds: 1));
        aired.sockets.last.send(statusBody('ws.status.on-air'));
        await tester.pump();
      }
      await tester.pump();
      expect(reads(), 2);
      await aired.drop(tester);
      await aired.pass(tester, const Duration(seconds: 40));
      expect(reads(), 2);
      expect(find.textContaining('NOT LIVE'), findsWidgets);
    });

    testWidgets('nothing overflows on a phone with text at 200%', (tester) async {
      await show(tester, whatAired(), size: const Size(320, 640), scale: 2);
      await aired.live(tester);
      await tester.pump();
      expect(tester.takeException(), isNull);
      await tester.tap(find.text(BoardWords.back));
      expect(back, 1);
    });
  });
}
