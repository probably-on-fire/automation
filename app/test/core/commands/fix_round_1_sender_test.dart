// Fix round 1, sending commands: after a timeout only the same id may follow, and only for
// a minute (review C1, I1); the sender itself enforces one press, one send, off until
// answered, and one new-id Try again per "busy" (I6); a command's own fields cannot
// overwrite the sender's (M4); Play now names its item (M7); the skip settle starts on any
// "done or maybe done" (M3); a cancelled or extra pointer never confirms a hold (M1, M2).
// Everything on the test clock.

import 'dart:async';
import 'dart:convert';
import 'dart:math';

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/commands/command_request.dart';
import 'package:aired_app/core/commands/command_sender.dart';
import 'package:aired_app/core/commands/press_rules.dart';
import 'package:aired_app/core/commands/request_id.dart';
import 'package:aired_app/core/core_words.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

/// Answers each command with the next example (null: never answers; 'hold': answers when
/// [release] is called), recording every body.
class Station {
  Station(this.answers);
  final List<String?> answers;
  final List<Map<String, Object?>> sent = [];
  final List<Completer<void>> _held = [];

  void release() => _held.removeAt(0).complete();

  late final http.Client client = MockClient((request) async {
    sent.add(jsonDecode(request.body) as Map<String, Object?>);
    var name = answers.removeAt(0);
    if (name == null) return Completer<http.Response>().future;
    if (name.startsWith('hold:')) {
      final c = Completer<void>();
      _held.add(c);
      await c.future;
      name = name.substring(5);
    }
    if (name == 'unreadable-200') return http.Response('not json', 200);
    return http.Response(jsonEncode(exampleBody(name)), exampleStatus(name));
  });

  List<Object?> get ids => [for (final b in sent) b['request_id']];
}

final StationStatus onAir = StationStatus.fromJson(statusWith('status.on-air'));

void main() {
  late FakeClock clock;
  late Station station;
  late Freshness level;

  CommandSender sender() => CommandSender(
        client: AiredApiClient(
          address: const AiredAddress('192.168.1.5'),
          key: () async => 'k' * 64,
          httpClient: station.client,
          clock: clock,
          scheduler: clock,
        ),
        station: 'wxyz-fm',
        freshness: () => level,
        labelSourceApp: () => true,
        ids: RequestIdMaker(Random(3)),
        clock: clock,
      );

  CommandRequest skip() =>
      CommandRequest.skip(onAir.now!, reason: Words.fixedReason('Skip', 'Studio tablet'));

  Future<PressResult> unanswered(Future<PressResult> sending) async {
    await settle();
    clock.advance(const Duration(seconds: 10));
    return sending;
  }

  setUp(() {
    clock = FakeClock();
    level = Freshness.live;
  });

  group('C1 and I1: after no answer, only the same id, and only for a minute', () {
    test('no answer: outcome unknown; Try again asks with the same id', () async {
      station = Station([null, 'commands.skip.duplicate']);
      final s = sender();
      final first = await unanswered(s.send(s.press(skip())));
      expect(first.outcomeUnknown, isTrue);
      expect(first.message, Words.noAnswer);
      clock.advance(const Duration(seconds: 30));
      expect(s.tryAgainAllowed(first), TryAgain.sameId);
      final again = await s.tryAgain(first);
      expect(station.ids, [station.ids.first, station.ids.first]);
      expect(again.accepted, isTrue, reason: "Aired's answer shows what actually happened");
    });

    test('the same press can never be sent again by send(): no fresh send after a timeout',
        () async {
      station = Station([null]);
      final s = sender();
      final p = s.press(skip());
      final first = await unanswered(s.send(p));
      expect(first.outcomeUnknown, isTrue);
      final r = await s.send(p);
      expect(r.result, isA<ApiNotSent<Object?>>());
      expect(r.message, CoreWords.alreadySent);
      expect(station.sent, hasLength(1));
    });

    test('from 60 s after the press, Try again is refused and nothing is sent', () async {
      station = Station([null]);
      final s = sender();
      final first = await unanswered(s.send(s.press(skip())));
      clock.advance(const Duration(seconds: 49, milliseconds: 999)); // 59.999 s after press
      expect(s.tryAgainAllowed(first), TryAgain.sameId);
      clock.advanceMs(1); // 60 s
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
      final late = await s.tryAgain(first);
      expect(late.result, isA<ApiNotSent<Object?>>());
      expect(late.message, CoreWords.tooLateToTryAgain);
      expect(station.sent, hasLength(1), reason: 'the press is dead; a new press is needed');
    });

    test('the window is well inside Aired\'s 10-minute memory of ids', () {
      expect(CommandSender.sameIdWindow, lessThanOrEqualTo(const Duration(minutes: 2)));
    });

    test('the press time is the steady clock at the press, not at the send', () async {
      station = Station([null]);
      final s = sender();
      final p = s.press(skip());
      clock.advance(const Duration(seconds: 55)); // a question left open
      final first = await unanswered(s.send(p)); // 65 s after the press
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
    });
  });

  group('I6: the sender itself keeps one press to one send', () {
    test('a double tap on the same press: one send', () async {
      station = Station(['hold:commands.skip']);
      final s = sender();
      final p = s.press(skip());
      final a = s.send(p);
      final b = s.send(p);
      await settle();
      station.release();
      expect((await a).accepted, isTrue);
      expect((await b).result, isA<ApiNotSent<Object?>>());
      expect(station.sent, hasLength(1));
    });

    test('a second press of the same control while the first is out: refused, not sent',
        () async {
      station = Station(['hold:commands.skip', 'commands.skip']);
      final s = sender();
      final a = s.send(s.press(skip()));
      await settle();
      expect(s.waiting(AiredControl.skip), isTrue);
      final b = await s.send(s.press(skip()));
      expect(b.message, CoreWords.stillWaiting);
      station.release();
      await a;
      expect(s.waiting(AiredControl.skip), isFalse);
      expect(station.sent, hasLength(1));
    });

    test('Try again while the same press is still out: refused', () async {
      station = Station([null, 'hold:commands.skip.duplicate']);
      final s = sender();
      final first = await unanswered(s.send(s.press(skip())));
      final again1 = s.tryAgain(first);
      final again2 = await s.tryAgain(first);
      expect(again2.message, CoreWords.stillWaiting);
      await settle();
      station.release();
      expect((await again1).accepted, isTrue);
      expect(station.sent, hasLength(2));
    });

    test('after "busy", Try again with a new id happens once only', () async {
      station = Station(['commands.503-not-taken', 'commands.skip']);
      final s = sender();
      final busy = await s.send(s.press(skip()));
      expect(s.tryAgainAllowed(busy), TryAgain.newId);
      final again = await s.tryAgain(busy);
      expect(again.accepted, isTrue);
      expect(s.tryAgainAllowed(busy), TryAgain.nothing);
      final twice = await s.tryAgain(busy);
      expect(twice.message, CoreWords.alreadyTriedAgain);
      expect(station.sent, hasLength(2));
      expect(station.ids[0], isNot(station.ids[1]));
    });

    test('Stop is not held up by a Skip in flight', () async {
      station = Station(['hold:commands.skip', 'commands.stop']);
      final s = sender();
      final a = s.send(s.press(skip()));
      await settle();
      final stop = await s.send(s.press(CommandRequest.stop(reason: 'Stop held')));
      expect(stop.accepted, isTrue);
      station.release();
      await a;
    });
  });

  group('M4: a command\'s own fields cannot overwrite the sender\'s', () {
    for (final name in ['source', 'request_id', 'command', 'reason', 'who']) {
      test('a field named $name is refused before sending', () async {
        station = Station([]);
        final s = sender();
        final r = await s.send(s.press(CommandRequest.other(
          command: 'live_on',
          control: AiredControl.liveOn,
          reason: 'Live on',
          fields: {name: 'mixed up', 'live_source': 'studio-2'},
        )));
        expect(r.result, isA<ApiNotSent<Object?>>());
        expect(station.sent, isEmpty);
      });
    }

    test('the body never lets fields win, even if built directly', () {
      final r = CommandRequest.other(
        command: 'live_on',
        control: AiredControl.liveOn,
        reason: 'Live on',
        fields: {'source': 'studio', 'live_source': 'studio-2'},
      );
      final body = r.body(requestId: 'abcdefghijklmnop', labelSourceApp: true);
      expect(body['source'], 'app');
      expect(body['live_source'], 'studio-2');
      expect(r.body(requestId: 'abcdefghijklmnop', labelSourceApp: false).containsKey('source'),
          isFalse);
    });
  });

  test('M7: Play now names the item it means', () async {
    station = Station(['commands.skip']);
    final s = sender();
    final next = onAir.next.first;
    await s.send(s.press(CommandRequest.playNow(
      itemId: next.itemId,
      logDate: next.logDate,
      reason: Words.fixedReason('Play now', 'Studio tablet'),
    )));
    final body = station.sent.single;
    expect(body['command'], 'play_now');
    expect(body['item_id'], next.itemId);
    expect(body['log_date'], next.logDate);
  });

  group('M3: the skip settle starts on "done or maybe done"', () {
    for (final answer in ['unreadable-200', 'commands.500-failed-part-way']) {
      test(answer, () async {
        station = Station([answer]);
        final s = sender();
        final guard = PressGuard(clock)..pressed();
        guard.answered(await s.send(s.press(skip())));
        clock.advanceMs(500);
        expect(guard.armed(status: onAir), isFalse, reason: 'a second tap must not skip again');
        clock.advanceMs(1500);
        expect(guard.armed(status: onAir), isTrue);
      });
    }

    test('no answer at all: also settles', () async {
      station = Station([null]);
      final s = sender();
      final guard = PressGuard(clock)..pressed();
      guard.answered(await unanswered(s.send(s.press(skip()))));
      expect(guard.armed(status: onAir), isFalse);
    });

    test('a refusal (nothing done) does not', () async {
      station = Station(['commands.skip.409-not-on-air']);
      final s = sender();
      final guard = PressGuard(clock)..pressed();
      guard.answered(await s.send(s.press(skip())));
      expect(guard.armed(status: onAir), isTrue);
    });
  });

  group('M1, M2: holds', () {
    late HoldToConfirm hold;
    setUp(() => hold = HoldToConfirm(clock));

    test('a cancelled pointer never confirms, even after the full time', () {
      hold.pointerDown(1);
      clock.advanceMs(1500);
      hold.pointerCancel(1);
      expect(hold.holding, isFalse);
      expect(hold.tick(), isFalse);
      expect(hold.pointerUp(1), isFalse);
    });

    test('a palm left on the button keeps the hold spoiled', () {
      hold
        ..pointerDown(1)
        ..pointerDown(2) // palm
        ..pointerUp(1);
      hold.pointerDown(3); // a new finger beside the palm
      clock.advanceMs(1500);
      expect(hold.tick(), isFalse);
      expect(hold.pointerUp(3), isFalse);
      hold.pointerUp(2); // the palm lifted: a clean start is possible again
      hold.pointerDown(4);
      clock.advanceMs(1000);
      expect(hold.tick(), isTrue);
    });
  });
}
