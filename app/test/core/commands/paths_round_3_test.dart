// Fix round 3: every path that ends in a request, one test per cell of the path table in
// app-A1-report.md ("Fix round 3"). Controller rulings R1 to R4. On the test clock.
//
// P1 a press · P2 a same-id repeat · P3 a new-id Try again after busy · P4 publishing a
// draft · P5 the audit look-up (reads only).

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
import 'package:aired_app/core/drafts/draft_publisher.dart';
import 'package:aired_app/core/drafts/draft_store.dart';
import 'package:aired_app/core/drafts/log_draft.dart';
import 'package:aired_app/core/drafts/log_edit.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/interruption.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

/// A pretend Aired. Each POST/PUT takes the next answer: an example name, `null` (never
/// answers), or `hold:<name>` (answers on [release]). `GET …/audit` answers [audit].
class Station {
  Station(this.answers);
  final List<String?> answers;
  final List<Map<String, Object?>> sent = [];
  final List<String> methods = [];
  final List<Map<String, Object?>> audit = [];
  final List<Completer<void>> _held = [];

  void release() => _held.removeAt(0).complete();

  void record(String id, String result) => audit.add({
        'time': '2026-12-11T20:10:01.2Z',
        'station': 'wxyz-fm',
        'who': 'unnamed',
        'source': 'app',
        'command': 'stop',
        'args': <String, Object?>{},
        'reason': 'r',
        'request_id': id,
        'result': result,
        'detail': 'stopped',
      });

  late final http.Client client = MockClient((request) async {
    methods.add(request.method);
    if (request.method == 'GET') return http.Response(jsonEncode({'audit': audit}), 200);
    sent.add(jsonDecode(request.body) as Map<String, Object?>);
    var name = answers.removeAt(0);
    if (name == null) return Completer<http.Response>().future;
    if (name.startsWith('hold:')) {
      final c = Completer<void>();
      _held.add(c);
      await c.future;
      name = name.substring(5);
    }
    return http.Response(jsonEncode(exampleBody(name)), exampleStatus(name));
  });

  List<Object?> get ids => [for (final b in sent) b['request_id']];
}

void main() {
  late FakeClock clock;
  late Station station;
  late Freshness level;

  AiredApiClient api() => AiredApiClient(
        address: const AiredAddress('192.168.1.5'),
        key: () async => 'k' * 64,
        httpClient: station.client,
        clock: clock,
        scheduler: clock,
      );

  CommandSender sender() => CommandSender(
        client: api(),
        station: 'wxyz-fm',
        freshness: () => level,
        labelSourceApp: () => true,
        ids: RequestIdMaker(Random(9)),
        clock: clock,
        wallClock: clock.wall,
      );

  CommandRequest stop() => CommandRequest.stop(reason: 'Stop held on the board');

  Future<T> afterDeadline<T>(Future<T> f) async {
    await settle();
    clock.advance(const Duration(seconds: 10));
    return f;
  }

  setUp(() {
    clock = FakeClock();
    level = Freshness.live;
  });

  group('P1 a press', () {
    test('bound: sent only within 10 s of the press (larger clock)', () async {
      station = Station(['commands.stop']);
      final s = sender();
      final late = s.press(stop());
      clock.sleep(const Duration(milliseconds: 10001));
      expect((await s.send(late)).message, CoreWords.pressTooOld);
      expect(station.sent, isEmpty);
    });

    test('used once, even when refused before sending', () async {
      station = Station(['commands.stop']);
      final s = sender();
      final p = s.press(CommandRequest.stop(reason: ''));
      await s.send(p);
      expect((await s.send(p)).message, CoreWords.alreadyUsed);
      expect(station.sent, isEmpty);
    });

    for (final kind in Interruption.values) {
      test('killed by $kind before it is sent (R4)', () async {
        station = Station(['commands.stop']);
        final s = sender();
        final p = s.press(stop());
        s.interrupted(kind);
        expect((await s.send(p)).message, CoreWords.pressTooOld);
        expect(station.sent, isEmpty);
      });
    }
  });

  group('P2 a same-id repeat (R2)', () {
    Future<(CommandSender, PressResult)> noAnswer({List<String?> then = const []}) async {
      station = Station([null, ...then]);
      final s = sender();
      return (s, await afterDeadline(s.send(s.press(stop()))));
    }

    test('a plain Try again tap sends nothing: it needs confirming again', () async {
      final (s, first) = await noAnswer();
      expect((await s.tryAgain(first)).message, CoreWords.confirmToRepeat);
      expect(station.sent, hasLength(1));
    });

    test('confirmed: sent once more with the same id; Aired de-duplicates', () async {
      final (s, first) = await noAnswer(then: ['commands.skip.duplicate']);
      final check = await s.checkRepeat(first);
      expect(check.offer, isNotNull);
      final repeat = s.confirmRepeat(check.offer!)!;
      expect(repeat.requestId, first.press.requestId);
      expect((await s.send(repeat)).accepted, isTrue);
      expect(station.ids, [station.ids.first, station.ids.first]);
    });

    test('the audit is asked first: if it shows the request, the outcome, no offer',
        () async {
      final (s, first) = await noAnswer();
      station.record(first.press.requestId, 'done');
      final check = await s.checkRepeat(first);
      expect(check.offer, isNull);
      expect(check.found!.outcome, LookedUp.done);
      expect(check.message, 'Aired did it: stopped.');
      expect(station.methods.where((m) => m != 'GET'), hasLength(1));
    });

    test('only while live: Stop, which is on while not live, is not offered a repeat',
        () async {
      final (s, first) = await noAnswer();
      level = Freshness.notLive;
      expect((await s.checkRepeat(first)).offer, isNull);
    });

    test("live at the send too: a confirmed repeat is not sent if the screen went not live",
        () async {
      final (s, first) = await noAnswer(then: ['commands.stop']);
      final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
      level = Freshness.notLive;
      expect((await s.send(repeat)).message, Words.notSentNotLive);
      expect(station.sent, hasLength(1));
    });

    test('bound: offered only within 60 s of the id being made (larger clock)', () async {
      final (s, first) = await noAnswer();
      clock.sleep(const Duration(seconds: 49, milliseconds: 999)); // 59.999 s
      final offer = (await s.checkRepeat(first)).offer;
      expect(offer, isNotNull);
      clock.advanceMs(1); // 60 s
      expect(s.confirmRepeat(offer!), isNull, reason: 'too late to confirm');
      expect((await s.checkRepeat(first)).offer, isNull);
    });

    test('bound: a confirmed repeat crossing the 60 s line is not sent', () async {
      final (s, first) = await noAnswer();
      clock.advance(const Duration(seconds: 45));
      final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
      clock.advance(const Duration(seconds: 6)); // 61 s since the id, 6 s since the confirm
      expect((await s.send(repeat)).message, CoreWords.tooLateToTryAgain);
      expect(station.sent, hasLength(1));
    });

    test('bound: sent within 10 s of its own confirmation', () async {
      final (s, first) = await noAnswer();
      final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
      clock.advanceMs(10001);
      expect((await s.send(repeat)).message, CoreWords.pressTooOld);
      expect(station.sent, hasLength(1));
    });

    test('once per confirmation: the offer confirms once, the repeat sends once', () async {
      final (s, first) = await noAnswer(then: [null]);
      final offer = (await s.checkRepeat(first)).offer!;
      final repeat = s.confirmRepeat(offer)!;
      expect(s.confirmRepeat(offer), isNull);
      final again = await afterDeadline(s.send(repeat));
      expect((await s.send(repeat)).message, CoreWords.alreadyUsed);
      expect(station.sent, hasLength(2));
      expect(again.outcomeUnknown, isTrue);
    });

    test('not while a send of that id is in flight', () async {
      final (s, first) = await noAnswer(then: ['hold:commands.stop']);
      final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
      final sending = s.send(repeat);
      await settle();
      expect(s.tryAgainAllowed(first), TryAgain.nothing);
      station.release();
      await sending;
    });

    for (final kind in Interruption.values) {
      test('killed by $kind since the failure', () async {
        final (s, first) = await noAnswer();
        s.interrupted(kind);
        expect((await s.checkRepeat(first)).offer, isNull);
        expect(station.sent, hasLength(1));
      });

      test('killed by $kind between the confirmation and the send', () async {
        final (s, first) = await noAnswer();
        final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
        s.interrupted(kind);
        expect((await s.send(repeat)).result, isA<ApiNotSent<Object?>>());
        expect(station.sent, hasLength(1));
      });
    }
  });

  group('P3 a new-id Try again after busy', () {
    Future<(CommandSender, PressResult)> busy({List<String?> then = const []}) async {
      station = Station(['commands.503-not-taken', ...then]);
      final s = sender();
      return (s, await s.send(s.press(stop())));
    }

    test('bound: within 10 s of the answer (larger clock)', () async {
      final (s, last) = await busy();
      clock.sleep(const Duration(seconds: 10));
      expect((await s.tryAgain(last)).result, isA<ApiNotSent<Object?>>());
      expect(station.sent, hasLength(1));
    });

    test('used once per busy answer, with a new id', () async {
      final (s, last) = await busy(then: ['commands.stop']);
      expect((await s.tryAgain(last)).accepted, isTrue);
      expect((await s.tryAgain(last)).message, CoreWords.alreadyTriedAgain);
      expect(station.sent, hasLength(2));
      expect(station.ids[0], isNot(station.ids[1]));
    });

    for (final kind in Interruption.values) {
      test('killed by $kind', () async {
        final (s, last) = await busy();
        s.interrupted(kind);
        expect((await s.tryAgain(last)).result, isA<ApiNotSent<Object?>>());
        expect(station.sent, hasLength(1));
      });
    }
  });

  group('P4 publishing a draft (R3)', () {
    late MemoryDraftStore store;
    LogDraft draft([List<String> remove = const ['b']]) {
      var d = LogDraft.start(
        station: 'wxyz-fm',
        date: '2026-12-11',
        baseVersion: 3,
        log: {
          'items': [
            {'id': 'a'},
            {'id': 'b'},
            {'id': 'c'},
          ],
        },
      );
      for (final id in remove) {
        d = d.edit(RemoveItem(id)).$1;
      }
      return d;
    }

    DraftPublisher publisher() => DraftPublisher(
          client: api(),
          station: 'wxyz-fm',
          freshness: () => level,
          labelSourceApp: () => true,
          store: store,
          ids: RequestIdMaker(Random(4)),
          clock: clock,
          wallClock: clock.wall,
        );

    setUp(() => store = MemoryDraftStore());

    test('refused, not sent, while the screen is not live', () async {
      station = Station([]);
      level = Freshness.notLive;
      final r = await publisher().publish(draft(), reason: 'x');
      expect(r, isA<NotPublished>());
      expect(r.message, Words.notSentNotLive);
      expect(station.sent, isEmpty);
    });

    test('one at a time: a second tap while one is in flight sends nothing', () async {
      station = Station(['hold:log.put']);
      final p = publisher();
      final first = p.publish(draft(), reason: 'x');
      await settle();
      expect(p.publishing, isTrue);
      final second = await p.publish(draft(), reason: 'x');
      expect(second.message, CoreWords.stillWaiting);
      station.release();
      expect(await first, isA<Published>());
      expect(station.sent, hasLength(1));
    });

    test('after an unknown outcome, the same draft again reuses the request id', () async {
      station = Station([null, 'log.put']);
      final p = publisher();
      expect(await afterDeadline(p.publish(draft(), reason: 'x')), isA<PublishUnknown>());
      expect(await p.publish(draft(), reason: 'x'), isA<Published>());
      expect(station.ids[1], station.ids[0]);
    });

    test('a changed draft after an unknown outcome gets a new id', () async {
      station = Station([null, 'log.put']);
      final p = publisher();
      await afterDeadline(p.publish(draft(), reason: 'x'));
      await p.publish(draft(['b', 'c']), reason: 'x');
      expect(station.ids[1], isNot(station.ids[0]));
    });

    test('bound: the id is reused only within 60 s', () async {
      station = Station([null, 'log.put']);
      final p = publisher();
      await afterDeadline(p.publish(draft(), reason: 'x'));
      clock.sleep(const Duration(seconds: 50));
      await p.publish(draft(), reason: 'x');
      expect(station.ids[1], isNot(station.ids[0]));
    });

    test("the person's own publish is never reported as someone else's", () async {
      station = Station([null, 'log.put.409-newer-version']);
      final p = publisher();
      await store.save(draft());
      await afterDeadline(p.publish(draft(), reason: 'x'));
      station.record(station.ids[0]! as String, 'done');
      clock.sleep(const Duration(minutes: 5)); // too late to reuse the id: a new one is sent
      final r = await p.publish(draft(), reason: 'x');
      expect(r, isA<Published>());
      expect(r.message, startsWith('Your earlier publish did go through'));
      expect(await store.list(), isEmpty);
    });

    test('own earlier publish, then more changes: kept, and said to be theirs', () async {
      station = Station([null, 'log.put.409-newer-version']);
      final p = publisher();
      await afterDeadline(p.publish(draft(), reason: 'x'));
      station.record(station.ids[0]! as String, 'done');
      final r = await p.publish(draft(['b', 'c']), reason: 'x');
      expect(r, isA<NewerVersion>());
      expect(r.message, startsWith('Your earlier publish did go through'));
    });

    test('someone else did publish: a stop, never a retry', () async {
      station = Station(['log.put.409-newer-version']);
      final r = await publisher().publish(draft(), reason: 'x');
      expect(r, isA<NewerVersion>());
      expect(r.message, startsWith('Sam published a newer version'));
      expect(station.sent, hasLength(1));
    });
  });

  group('P5 the audit look-up (R1, R7)', () {
    test('reads only', () async {
      station = Station([null]);
      final s = sender();
      final first = await afterDeadline(s.send(s.press(stop())));
      await s.lookUp(first);
      expect(station.methods, ['POST', 'GET']);
    });

    test('"no record" only from the last send + the time it could still arrive', () async {
      station = Station([null, null]);
      final s = sender();
      final first = await afterDeadline(s.send(s.press(stop())));
      clock.advance(const Duration(seconds: 25)); // 35 s after the press
      final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
      await afterDeadline(s.send(repeat)); // re-sent at 35 s, gave up at 45 s
      clock.advance(const Duration(seconds: 9)); // 54 s: 19 s after the re-send
      expect((await s.lookUp(first)).outcome, LookedUp.unknown);
      clock.advanceMs(1000); // 20 s after the re-send
      final r = await s.lookUp(first);
      expect(r.outcome, LookedUp.noRecord);
      expect(r.message, 'Aired has no record of it. Look at what is on air before pressing again.');
    });

    test('never "no record" while a send of that id is in flight', () async {
      station = Station([null, 'hold:commands.stop']);
      final s = sender();
      final first = await afterDeadline(s.send(s.press(stop())));
      clock.advance(const Duration(seconds: 30));
      final repeat = s.confirmRepeat((await s.checkRepeat(first)).offer!)!;
      final sending = s.send(repeat);
      await settle();
      clock.advance(const Duration(seconds: 9)); // still out
      expect(s.waiting(repeat.request.control), isTrue);
      expect((await s.lookUp(first)).outcome, LookedUp.unknown);
      station.release();
      await sending;
    });
  });
}
