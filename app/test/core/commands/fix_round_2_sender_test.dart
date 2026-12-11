// Fix round 2, sending commands: no on-air command is ever sent more than a few seconds
// after a deliberate human action, by any path. Time asleep counts (N1); a "busy" Try again
// lasts 10 s and dies on any interruption (N2); a refused press is dead (N7); after no
// answer, Aired's audit says what happened, with nothing sent (N4). On the test clock.

import 'dart:async';
import 'dart:convert';
import 'dart:math';

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/commands/command_request.dart';
import 'package:aired_app/core/commands/command_sender.dart';
import 'package:aired_app/core/commands/request_id.dart';
import 'package:aired_app/core/core_words.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/interruption.dart';
import 'package:aired_app/core/live/live_connection.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

/// Answers commands with the next example (null: never answers); `GET …/audit` with
/// [audit].
class Station {
  Station(this.answers);
  final List<String?> answers;
  final List<Map<String, Object?>> sent = [];
  Object? audit;
  int auditReads = 0;

  late final http.Client client = MockClient((request) async {
    if (request.method == 'GET') {
      auditReads++;
      return http.Response(jsonEncode(audit), 200);
    }
    sent.add(jsonDecode(request.body) as Map<String, Object?>);
    final name = answers.removeAt(0);
    if (name == null) return Completer<http.Response>().future;
    return http.Response(jsonEncode(exampleBody(name)), exampleStatus(name));
  });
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
        ids: RequestIdMaker(Random(5)),
        clock: clock,
        wallClock: clock.wall,
      );

  CommandRequest stop() => CommandRequest.stop(reason: 'Stop held on the board');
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

  group('N1: the same-id window counts time asleep, and dies on any suspend', () {
    test('15 minutes asleep (steady clock stopped): Try again is refused', () async {
      station = Station([null]);
      final s = sender();
      final first = await unanswered(s.send(s.press(stop())));
      clock.sleep(const Duration(minutes: 15));
      level = Freshness.notLive; // Stop is on even while not live
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
      final again = await s.tryAgain(first);
      expect(again.message, CoreWords.tooLateToTryAgain);
      expect(station.sent, hasLength(1));
    });

    test('a short sleep, inside the window, still counts: 59 s by the wall clock', () async {
      station = Station([null]);
      final s = sender();
      final first = await unanswered(s.send(s.press(stop())));
      clock.sleep(const Duration(seconds: 49)); // 10 s steady + 49 s asleep = 59 s
      expect(s.tryAgainAllowed(first), TryAgain.sameId);
      clock.sleep(const Duration(seconds: 1));
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
    });

    test('the wall clock set back never shortens it', () async {
      station = Station([null]);
      final s = sender();
      final first = await unanswered(s.send(s.press(stop())));
      clock.sleep(const Duration(hours: -2));
      clock.advance(const Duration(seconds: 50));
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
    });

    for (final kind in [Interruption.suspended, Interruption.clockJump]) {
      test('$kind kills it outright, whatever the clocks say', () async {
        station = Station([null]);
        final s = sender();
        final first = await unanswered(s.send(s.press(stop())));
        s.interrupted(kind);
        expect(s.tryAgainAllowed(first), TryAgain.nothing);
        expect((await s.tryAgain(first)).result, isA<ApiNotSent<Object?>>());
        expect(station.sent, hasLength(1));
      });
    }

    test('a staleness change does not kill a same-id repeat (it only asks)', () async {
      station = Station([null]);
      final s = sender();
      final first = await unanswered(s.send(s.press(stop())));
      s.interrupted(Interruption.stalenessChanged);
      expect(s.tryAgainAllowed(first), TryAgain.sameId);
    });

    test('a press made before a suspend is never sent', () async {
      station = Station([]);
      final s = sender();
      final p = s.press(stop());
      s.interrupted(Interruption.suspended);
      expect((await s.send(p)).message, CoreWords.pressTooOld);
      expect(station.sent, isEmpty);
    });

    test('a press is sent only within 10 s of being made, on either clock', () async {
      station = Station(['commands.stop']);
      final s = sender();
      final p = s.press(stop());
      clock.sleep(const Duration(seconds: 11));
      expect((await s.send(p)).message, CoreWords.pressTooOld);
      final fresh = s.press(stop());
      clock.advanceMs(9999);
      expect((await s.send(fresh)).accepted, isTrue);
    });
  });

  group('N2: a "busy" Try again lasts 10 s and dies on any interruption', () {
    test('inside 10 s of the answer: offered; from 10 s: dead', () async {
      station = Station(['commands.503-not-taken']);
      final s = sender();
      final busy = await s.send(s.press(stop()));
      clock.advanceMs(9999);
      expect(s.tryAgainAllowed(busy), TryAgain.newId);
      clock.advanceMs(1);
      expect(s.tryAgainAllowed(busy), TryAgain.nothing);
      final late = await s.tryAgain(busy);
      expect(late.result, isA<ApiNotSent<Object?>>());
      expect(station.sent, hasLength(1), reason: 'a new Stop needs a new hold');
    });

    test('30 minutes later (the Try again button left up): nothing is sent', () async {
      station = Station(['commands.503-not-taken']);
      final s = sender();
      final busy = await s.send(s.press(stop()));
      clock.advance(const Duration(minutes: 30));
      expect((await s.tryAgain(busy)).result, isA<ApiNotSent<Object?>>());
      expect(station.sent, hasLength(1));
    });

    test('time asleep counts', () async {
      station = Station(['commands.503-not-taken']);
      final s = sender();
      final busy = await s.send(s.press(stop()));
      clock.sleep(const Duration(seconds: 30));
      expect(s.tryAgainAllowed(busy), TryAgain.nothing);
    });

    for (final kind in Interruption.values) {
      test('$kind kills it', () async {
        station = Station(['commands.503-not-taken']);
        final s = sender();
        final busy = await s.send(s.press(stop()));
        s.interrupted(kind);
        expect(s.tryAgainAllowed(busy), TryAgain.nothing);
        expect((await s.tryAgain(busy)).result, isA<ApiNotSent<Object?>>());
        expect(station.sent, hasLength(1));
      });
    }

    test('inside the window, it is sent once with a new id', () async {
      station = Station(['commands.503-not-taken', 'commands.stop']);
      final s = sender();
      final busy = await s.send(s.press(stop()));
      clock.advanceMs(3000);
      expect((await s.tryAgain(busy)).accepted, isTrue);
      expect(station.sent[1]['request_id'], isNot(station.sent[0]['request_id']));
    });
  });

  group('the sender follows the live connection', () {
    test('a suspend reported by the connection kills Try again', () async {
      station = Station([null]);
      final s = sender();
      final connection = LiveConnection(
        station: 'wxyz-fm',
        address: const AiredAddress('192.168.1.5'),
        key: () async => 'b' * 64,
        open: (uri, key) async => FakeLiveSocket(),
        probe: () async => const ApiNotSent(''),
        clock: clock,
        scheduler: clock,
        wallClock: clock.wall,
      );
      s.follow(connection);
      final first = await unanswered(s.send(s.press(stop())));
      connection.suspended();
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
      await connection.dispose();
    });
  });

  group('N7: a press refused before sending is dead', () {
    test('refused as not live, it is never sent when the display comes back', () async {
      station = Station(['commands.skip']);
      final s = sender();
      final p = s.press(skip());
      level = Freshness.notLive;
      expect((await s.send(p)).message, Words.notSentNotLive);
      level = Freshness.live;
      final again = await s.send(p);
      expect(again.message, CoreWords.alreadyUsed);
      expect(station.sent, isEmpty);
    });

    test('refused for a bad value, it stays refused', () async {
      station = Station([]);
      final s = sender();
      final p = s.press(CommandRequest.stop(reason: ''));
      await s.send(p);
      expect((await s.send(p)).message, CoreWords.alreadyUsed);
      expect(station.sent, isEmpty);
    });
  });

  group("N4: after no answer, Aired's audit says what happened, with nothing sent", () {
    Map<String, Object?> line(String id, String result, {String? detail, String? error}) => {
          'time': '2026-12-11T20:10:01.2Z',
          'station': 'wxyz-fm',
          'who': 'unnamed',
          'source': 'app',
          'command': 'stop',
          'args': <String, Object?>{},
          'reason': 'Stop held on the board',
          'request_id': id,
          'result': result,
          'detail': ?detail,
          'error': ?error,
        };

    Future<(CommandSender, PressResult)> noAnswer() async {
      station = Station([null]);
      final s = sender();
      return (s, await unanswered(s.send(s.press(stop()))));
    }

    test('done', () async {
      final (s, first) = await noAnswer();
      station.audit = {
        'audit': [line(first.press.requestId, 'done', detail: 'stopped')],
      };
      final r = await s.lookUp(first);
      expect(r.outcome, LookedUp.done);
      expect(r.message, 'Aired did it: stopped.');
      expect(station.sent, hasLength(1), reason: 'looking up sends nothing');
    });

    test('refused', () async {
      final (s, first) = await noAnswer();
      station.audit = {
        'audit': [line(first.press.requestId, 'refused', error: 'already stopped')],
      };
      expect((await s.lookUp(first)).outcome, LookedUp.notDone);
    });

    test('a duplicate line alone does not decide; the first result does', () async {
      final (s, first) = await noAnswer();
      station.audit = {
        'audit': [
          line(first.press.requestId, 'done'),
          line(first.press.requestId, 'duplicate'),
        ],
      };
      expect((await s.lookUp(first)).outcome, LookedUp.done);
    });

    test('not in the record: unknown while it could still arrive, then not received',
        () async {
      final (s, first) = await noAnswer();
      station.audit = {'audit': <Object?>[]};
      expect((await s.lookUp(first)).outcome, LookedUp.unknown);
      clock.advance(const Duration(seconds: 10)); // 20 s after the press
      final r = await s.lookUp(first);
      expect(r.outcome, LookedUp.notReceived);
      expect(r.message, CoreWords.lookedUpNotReceived);
    });

    test('works after the Try-again window too', () async {
      final (s, first) = await noAnswer();
      clock.advance(const Duration(minutes: 5));
      station.audit = {
        'audit': [line(first.press.requestId, 'done')],
      };
      expect((await s.lookUp(first)).outcome, LookedUp.done);
    });
  });
}
