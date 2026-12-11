// The board's five controls (design 8.1, 9, 10): the real confirmation rules, every command
// through the app core's sender, the result line, "may not have been done", looking it up,
// and sending the same request again only after a full confirmation.

import 'package:aired_app/core/commands/command_sender.dart';
import 'package:aired_app/features/board/board_screen.dart';
import 'package:aired_app/features/board/board_words.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  late PretendStation aired;

  setUp(() => aired = PretendStation());

  Future<void> show(WidgetTester tester, {String status = 'ws.status.on-air'}) async {
    addTearDown(aired.close);
    await pumpScreen(
      tester,
      BoardScreen(
        session: aired.session,
        controller: aired.controller,
        onOpenAlarms: () {},
        onOpenMenu: () {},
        onPairAgain: () {},
      ),
    );
    await aired.live(tester, status);
  }

  Future<void> tap(WidgetTester tester, String label) async {
    await tester.tap(button(label).first);
    await tester.pump();
    await tester.pump();
  }

  /// Holds STOP for [ms], moving the fake clock and the frames together.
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

  String answered(String example) =>
      Words.airedAnswered((exampleBody(example)! as Map<String, Object?>)['detail']! as String);

  group('Skip this', () {
    testWidgets('asks once, naming the item; nothing is sent before the Yes', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      expect(find.text(BoardWords.skipQuestion('"Blue Sky Morning"')), findsOneWidget);
      expect(aired.commands, isEmpty);
      await tap(tester, BoardWords.skipYes);
      expect(aired.commands, hasLength(1));
      final sent = aired.commands.single;
      expect(sent['command'], 'skip');
      expect(sent['item_id'], 's0412');
      expect(sent['log_date'], '2026-12-11');
      expect(sent['request_id'], isA<String>());
      expect(sent['reason'], isA<String>());
      expect(sent['source'], 'app');
      expect(find.text(answered('commands.skip')), findsOneWidget);
      expect(find.text(BoardWords.skipQuestion('"Blue Sky Morning"')), findsNothing);
    });

    testWidgets('No sends nothing', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, Words.no);
      expect(aired.commands, isEmpty);
      expect(find.text(BoardWords.skipQuestion('"Blue Sky Morning"')), findsNothing);
    });

    testWidgets('while the question is open the other on-air buttons are off', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      expect(isOn(tester, BoardWords.skip), isFalse);
      expect(isOn(tester, BoardWords.playNow), isFalse);
    });

    testWidgets('the button is off until Aired answers, and a second tap sends nothing',
        (tester) async {
      aired.commandAnswers.add(null);
      await show(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, BoardWords.skipYes);
      expect(aired.commands, hasLength(1));
      expect(isOn(tester, BoardWords.skip), isFalse);
      expect(find.textContaining(Words.sending), findsWidgets);
      await tester.tap(button(BoardWords.skip).first, warnIfMissed: false);
      await tester.pump();
      expect(find.text(BoardWords.skipQuestion('"Blue Sky Morning"')), findsNothing);
      expect(aired.commands, hasLength(1));
    });

    testWidgets('after the answer Skip stays off until the status shows another item or '
        '2 seconds pass (design 9.3)', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, BoardWords.skipYes);
      expect(isOn(tester, BoardWords.skip), isFalse);
      await aired.send(tester, scenarioStatus('scenario.silent', 3));
      expect(isOn(tester, BoardWords.skip), isTrue);
    });

    testWidgets('the display stops being live with the question open: the question is '
        'replaced by "Not sent", and Yes is gone (design 9.2)', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(find.text(BoardWords.skipYes), findsNothing);
      expect(find.text(Words.notSentNotLive), findsOneWidget);
      expect(aired.commands, isEmpty);
      // Back live: the old question does not come back.
      await aired.send(tester, statusBody('ws.status.on-air'));
      expect(find.text(BoardWords.skipYes), findsNothing);
      await tap(tester, BoardWords.close);
      expect(find.text(Words.notSentNotLive), findsNothing);
      expect(aired.commands, isEmpty);
    });

    testWidgets('the item ends with the question open: nothing is sent for the next item',
        (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      await aired.send(tester, scenarioStatus('scenario.silent', 3));
      expect(find.text(BoardWords.skipYes), findsNothing);
      expect(find.text(BoardWords.itemGone('"Blue Sky Morning"')), findsOneWidget);
      expect(aired.commands, isEmpty);
    });

    testWidgets("a refusal is shown in Aired's own words, as not done", (tester) async {
      aired.commandAnswers.add('commands.skip.409-not-on-air');
      await show(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, BoardWords.skipYes);
      final error =
          (exampleBody('commands.skip.409-not-on-air')! as Map<String, Object?>)['error']!
              as String;
      expect(find.textContaining(error), findsOneWidget);
      expect(find.text(Words.tryAgain), findsNothing);
    });
  });

  group('Play now', () {
    testWidgets('lists what is next, asks once naming the item, then sends', (tester) async {
      aired.commandAnswers.add('commands.play-now');
      await show(tester);
      await tap(tester, BoardWords.playNow);
      expect(find.text(BoardWords.playNowChoose), findsOneWidget);
      expect(aired.commands, isEmpty);
      await tap(tester, 'Take It Slow');
      expect(find.text(BoardWords.playNowQuestion('"Take It Slow"')), findsOneWidget);
      expect(aired.commands, isEmpty);
      await tap(tester, BoardWords.playNowYes);
      final sent = aired.commands.single;
      expect(sent['command'], 'play_now');
      expect(sent['item_id'], 's0414');
      expect(sent['log_date'], '2026-12-11');
      expect(find.text(answered('commands.play-now')), findsOneWidget);
    });

    testWidgets('closing the list sends nothing; not live closes it', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.playNow);
      await tap(tester, Words.no);
      expect(find.text(BoardWords.playNowChoose), findsNothing);
      await tap(tester, BoardWords.playNow);
      await aired.pass(tester, const Duration(milliseconds: 3500));
      expect(find.text(BoardWords.playNowChoose), findsNothing);
      expect(find.text(Words.notSentNotLive), findsOneWidget);
      expect(aired.commands, isEmpty);
    });
  });

  group('Stop and Back to log', () {
    testWidgets('a tap on STOP sends nothing; holding it for a second sends Stop',
        (tester) async {
      aired.commandAnswers.add('commands.stop');
      await show(tester);
      await tap(tester, BoardWords.stop);
      aired.clock.advanceMs(2000);
      await tester.pump(const Duration(seconds: 2));
      expect(aired.commands, isEmpty);
      await holdStop(tester);
      expect(aired.commands.single['command'], 'stop');
      expect(find.text(answered('commands.stop')), findsOneWidget);
    });

    testWidgets('holding STOP and letting go early sends nothing', (tester) async {
      await show(tester);
      await holdStop(tester, ms: 600);
      aired.clock.advanceMs(2000);
      await tester.pump(const Duration(seconds: 2));
      expect(aired.commands, isEmpty);
    });

    testWidgets('BACK TO LOG is one tap with no question (the safe direction)',
        (tester) async {
      aired.commandAnswers.add('commands.resume');
      await show(tester, status: 'status.stopped');
      await tap(tester, BoardWords.backToLog);
      expect(aired.commands.single['command'], 'resume');
      expect(find.text(answered('commands.resume')), findsOneWidget);
    });

    testWidgets('STOP still works while the display is not live', (tester) async {
      aired.commandAnswers.add('commands.stop');
      await show(tester);
      await aired.pass(tester, const Duration(milliseconds: 3500));
      await holdStop(tester);
      expect(aired.commands.single['command'], 'stop');
    });
  });

  group('when Aired does not answer (design 9.3, contract 10)', () {
    Future<void> skipWithNoAnswer(WidgetTester tester) async {
      aired.commandAnswers.add('connection-fails');
      await show(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, BoardWords.skipYes);
      await tester.pump();
    }

    testWidgets('the line says it may not have been done, and offers Try again and '
        'Check what happened; nothing is sent again by itself', (tester) async {
      await skipWithNoAnswer(tester);
      expect(find.text(Words.noAnswer), findsOneWidget);
      expect(find.text(Words.tryAgain), findsOneWidget);
      expect(find.text(BoardWords.checkWhatHappened), findsOneWidget);
      aired.clock.advance(const Duration(seconds: 4));
      await tester.pump();
      expect(aired.commands, hasLength(1));
    });

    testWidgets('Check what happened reads the record and sends nothing', (tester) async {
      await skipWithNoAnswer(tester);
      final id = aired.commands.single['request_id']! as String;
      aired.auditExtra.add({
        'time': '2026-12-11T20:14:07.7Z',
        'station': 'wxyz-fm',
        'who': 'Studio tablet',
        'source': 'app',
        'command': 'skip',
        'args': {'item_id': 's0412', 'log_date': '2026-12-11'},
        'reason': 'Skip',
        'request_id': id,
        'result': 'done',
        'from_block': 179702004765,
        'detail': 'skipped item s0412 (Blue Sky Morning)',
      });
      await tap(tester, BoardWords.checkWhatHappened);
      await tester.pump();
      expect(aired.commands, hasLength(1));
      expect(aired.gets.where((p) => p.endsWith('/audit')), hasLength(1));
      expect(find.textContaining('skipped item s0412 (Blue Sky Morning)'), findsOneWidget);
      expect(find.text(Words.tryAgain), findsNothing);
    });

    testWidgets('Try again first asks the record; when it has no trace, the same request '
        'goes again only after the question is answered Yes again, with the same id',
        (tester) async {
      await skipWithNoAnswer(tester);
      final id = aired.commands.single['request_id'];
      await tap(tester, Words.tryAgain);
      await tester.pump();
      expect(aired.commands, hasLength(1), reason: 'Try again itself sends nothing');
      expect(find.text(BoardWords.skipAgainQuestion('"Blue Sky Morning"')), findsOneWidget);
      await tap(tester, BoardWords.sendAgain);
      await tester.pump();
      expect(aired.commands, hasLength(2));
      expect(aired.commands.last['request_id'], id);
      expect(aired.commands.last['item_id'], 's0412');
      expect(find.text(answered('commands.skip')), findsOneWidget);
    });

    testWidgets('Try again, then No: nothing is sent', (tester) async {
      await skipWithNoAnswer(tester);
      await tap(tester, Words.tryAgain);
      await tester.pump();
      await tap(tester, Words.no);
      expect(aired.commands, hasLength(1));
    });

    testWidgets('Try again is not offered once its few seconds have passed', (tester) async {
      await skipWithNoAnswer(tester);
      await aired.send(tester, statusBody('ws.status.on-air'));
      aired.clock.advance(CommandSender.sameIdWindow + const Duration(seconds: 1));
      await aired.send(tester, statusBody('ws.status.on-air'));
      expect(find.text(Words.tryAgain), findsNothing);
      expect(find.text(BoardWords.checkWhatHappened), findsOneWidget);
    });

    testWidgets('Stop with no answer: Try again asks the record, then the hold itself '
        'sends the same request again', (tester) async {
      aired.commandAnswers.addAll(['connection-fails', 'commands.stop']);
      await show(tester);
      await holdStop(tester);
      await tester.pump();
      final id = aired.commands.single['request_id'];
      expect(find.text(Words.noAnswer), findsOneWidget);
      await tap(tester, Words.tryAgain);
      await tester.pump();
      expect(aired.commands, hasLength(1));
      expect(find.textContaining(BoardWords.confirmAgain(BoardWords.stop)), findsOneWidget);
      await holdStop(tester);
      await tester.pump();
      expect(aired.commands, hasLength(2));
      expect(aired.commands.last['request_id'], id);
      expect(find.text(answered('commands.stop')), findsOneWidget);
    });
  });

  group('when Aired is busy (contract 10)', () {
    testWidgets('"busy" offers Try again, which sends once with a new id', (tester) async {
      aired.commandAnswers.addAll(['commands.503-not-taken', 'commands.skip']);
      await show(tester);
      await tap(tester, BoardWords.skip);
      await tap(tester, BoardWords.skipYes);
      await tester.pump();
      final first = aired.commands.single['request_id'];
      expect(find.text(Words.tryAgain), findsOneWidget);
      await tap(tester, Words.tryAgain);
      await tester.pump();
      expect(aired.commands, hasLength(2));
      expect(aired.commands.last['request_id'], isNot(first));
      expect(find.text(answered('commands.skip')), findsOneWidget);
    });
  });

  group('leaving the screen', () {
    testWidgets('an open question is closed and nothing can be sent from it', (tester) async {
      await show(tester);
      await tap(tester, BoardWords.skip);
      aired.session.navigatedAway();
      await tester.pump();
      expect(find.text(BoardWords.skipYes), findsNothing);
      expect(aired.commands, isEmpty);
    });
  });
}
