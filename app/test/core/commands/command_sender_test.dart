// Every row of design table 9.3 ("Double taps, slow answers and two people at once") and
// contract 10 (request ids and sending again), against a pretend Aired that answers with
// the contract's own example files.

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
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

/// A pretend Aired: answers each command with the next example in [answers] (or hangs, for
/// `null`), and records every body it was sent.
class PretendAired {
  PretendAired(this.answers);
  final List<String?> answers;
  final List<Map<String, Object?>> sent = [];

  late final http.Client client = MockClient((request) async {
    sent.add(jsonDecode(request.body) as Map<String, Object?>);
    final name = answers.removeAt(0);
    if (name == null) return Completer<http.Response>().future; // never answers
    if (name == 'connection-fails') throw http.ClientException('connection refused');
    return http.Response(jsonEncode(exampleBody(name)), exampleStatus(name),
        headers: {'content-type': 'application/json'});
  });
}

final StationStatus onAir = StationStatus.fromJson(statusWith('status.on-air'));

void main() {
  late PretendAired aired;
  late Freshness level;
  late bool roles;

  /// The test clock: the 10 s deadline and the Try-again window run on it, never real time.
  late FakeClock tc;

  CommandSender sender() => CommandSender(
        client: AiredApiClient(
          address: const AiredAddress('192.168.1.5'),
          key: () async => 'k' * 64,
          httpClient: aired.client,
          clock: tc,
          scheduler: tc,
        ),
        station: 'wxyz-fm',
        freshness: () => level,
        labelSourceApp: () => roles,
        ids: RequestIdMaker(Random(7)),
        clock: tc,
      );

  /// Waits out the 10 s deadline on the test clock for a send Aired never answers.
  Future<PressResult> afterDeadline(Future<PressResult> sending) async {
    await settle();
    tc.advance(const Duration(seconds: 10));
    return sending;
  }

  CommandRequest skip() =>
      CommandRequest.skip(onAir.now!, reason: Words.fixedReason('Skip', 'Studio tablet'));

  setUp(() {
    level = Freshness.live;
    roles = true;
    tc = FakeClock();
  });

  group('every press gets its own request id, made at the moment of the press', () {
    test('two presses, two ids, each a valid id', () {
      aired = PretendAired([]);
      final s = sender();
      final a = s.press(skip());
      final b = s.press(skip());
      expect(a.requestId, isNot(b.requestId));
      expect(RequestIdMaker.pattern.hasMatch(a.requestId), isTrue);
      expect(a.requestId.length, greaterThanOrEqualTo(10));
    });

    test('the id is sent with the command', () async {
      aired = PretendAired(['commands.skip']);
      final s = sender();
      final p = s.press(skip());
      await s.send(p);
      expect(aired.sent.single['request_id'], p.requestId);
    });
  });

  group('every on-air command names the item it means', () {
    test('Skip sends item_id and log_date from the status shown', () async {
      aired = PretendAired(['commands.skip']);
      final s = sender();
      await s.send(s.press(skip()));
      final body = aired.sent.single;
      expect(body['command'], 'skip');
      expect(body['item_id'], 's0412');
      expect(body['log_date'], '2026-12-11');
      expect(body['reason'], 'Skip pressed on the board (Studio tablet)');
    });

    test('two screens at once: the second gets Aired\'s "no longer on air" sentence', () async {
      aired = PretendAired(['commands.skip', 'commands.skip.409-not-on-air']);
      final first = sender();
      final second = sender();
      final r1 = await first.send(first.press(skip()));
      final r2 = await second.send(second.press(skip()));
      expect(r1.accepted, isTrue);
      expect(r2.result, isA<ApiRefused<Object?>>());
      expect(r2.message, (exampleBody('commands.skip.409-not-on-air')! as Map)['error']);
      expect(r2.tryAgain, TryAgain.nothing);
    });
  });

  group('a button is off from the press until Aired answers (or 10 s pass)', () {
    test('off while waiting, on after the answer', () async {
      aired = PretendAired(['commands.stop']);
      final clock = FakeClock();
      final guard = PressGuard(clock);
      final s = sender();
      final p = s.press(CommandRequest.stop(reason: 'Stop held on the board'));
      guard.pressed();
      expect(guard.armed(status: onAir), isFalse);
      guard.answered(await s.send(p));
      expect(guard.armed(status: onAir), isTrue);
    });

    test('on again after 10 s with no answer', () {
      final clock = FakeClock();
      final guard = PressGuard(clock)..pressed();
      clock.advanceMs(9999);
      expect(guard.armed(status: onAir), isFalse);
      clock.advanceMs(1);
      expect(guard.armed(status: onAir), isTrue);
    });
  });

  group('Skip does not re-arm until the screen has seen the result', () {
    late FakeClock clock;
    late PressGuard guard;

    setUp(() async {
      aired = PretendAired(['commands.skip']);
      clock = FakeClock();
      guard = PressGuard(clock);
      final s = sender();
      guard.pressed();
      guard.answered(await s.send(s.press(skip())));
    });

    test('stays off while the status still shows the skipped item', () {
      clock.advanceMs(1999);
      expect(guard.armed(status: onAir), isFalse);
    });

    test('re-arms when the status shows a different item on air', () {
      final moved = StationStatus.fromJson(statusWith('status.on-air', {
        'now': {...(statusWith('status.on-air')['next']! as List).first as Map<String, Object?>},
      }));
      expect(guard.armed(status: moved), isTrue);
    });

    test('re-arms after 2 s whatever the status says', () {
      clock.advanceMs(2000);
      expect(guard.armed(status: onAir), isTrue);
    });

    test('two fast taps skip one item: the second tap finds the button off', () {
      clock.advanceMs(150);
      expect(guard.armed(status: onAir), isFalse);
      expect(aired.sent, hasLength(1));
    });
  });

  group('no answer within 10 seconds', () {
    test('says it may not have been done, and Try again resends the SAME id', () async {
      aired = PretendAired([null, 'commands.skip.duplicate']);
      final s = sender();
      final first = await afterDeadline(s.send(s.press(skip())));
      expect(first.result, isA<ApiNoAnswer<Object?>>());
      expect(first.message, 'Aired did not answer, so it may not have been done.');
      expect(first.tryAgain, TryAgain.sameId);
      final again = await s.tryAgain(first);
      expect(aired.sent[1]['request_id'], aired.sent[0]['request_id']);
      expect(again.accepted, isTrue);
      expect(again.message, startsWith('Aired answered: '));
    });

    test('a connection that fails is treated the same', () async {
      aired = PretendAired(['connection-fails']);
      final s = sender();
      final r = await s.send(s.press(skip()));
      expect(r.result, isA<ApiNoAnswer<Object?>>());
      expect(r.tryAgain, TryAgain.sameId);
    });
  });

  test('after Aired says it was busy and did nothing, Try again uses a NEW id', () async {
    aired = PretendAired(['commands.503-not-taken', 'commands.skip']);
    final s = sender();
    final first = await s.send(s.press(skip()));
    expect(first.result, isA<ApiBusy<Object?>>());
    expect(first.tryAgain, TryAgain.newId);
    await s.tryAgain(first);
    expect(aired.sent[1]['request_id'], isNot(aired.sent[0]['request_id']));
  });

  group('what comes back decides Try again (contract 10, rule 4)', () {
    final cases = <String, (Type, TryAgain, bool?)>{
      'commands.skip': (ApiOk<Object?>, TryAgain.nothing, true),
      'commands.skip.duplicate': (ApiOk<Object?>, TryAgain.nothing, true),
      'commands.assistant.202-waiting': (ApiAsked<Object?>, TryAgain.nothing, false),
      'commands.skip.400-half-named': (ApiRefused<Object?>, TryAgain.nothing, false),
      'error.403.not-allowed': (ApiRefused<Object?>, TryAgain.nothing, false),
      'commands.skip.404-nothing-to-skip': (ApiRefused<Object?>, TryAgain.nothing, false),
      'commands.skip.409-not-on-air': (ApiRefused<Object?>, TryAgain.nothing, false),
      'commands.reload-log.422-cannot-play': (ApiRefused<Object?>, TryAgain.nothing, false),
      'commands.assistant.429-too-many-waiting': (ApiRefused<Object?>, TryAgain.nothing, false),
      'commands.503-not-taken': (ApiBusy<Object?>, TryAgain.newId, false),
      'commands.500-failed-part-way': (ApiFailed<Object?>, TryAgain.nothing, null),
      'error.401.no-token': (ApiSignedOut<Object?>, TryAgain.nothing, false),
    };
    for (final MapEntry(key: name, value: (type, again, done)) in cases.entries) {
      test(name, () async {
        aired = PretendAired([name]);
        final s = sender();
        final r = await s.send(s.press(skip()));
        expect(r.result.runtimeType.toString().split('<').first,
            type.toString().split('<').first);
        expect(r.tryAgain, again);
        expect(r.result.done, done);
        if (again == TryAgain.nothing) {
          expect(s.tryAgainAllowed(r), TryAgain.nothing);
          expect((await s.tryAgain(r)).result, isA<ApiNotSent<Object?>>());
        }
        expect(aired.sent, hasLength(1), reason: 'never sent again by itself');
      });
    }

    test("a refusal shows Aired's own sentence, exactly", () async {
      aired = PretendAired(['commands.stop.409-already-stopped']);
      final s = sender();
      final r = await s.send(s.press(CommandRequest.stop(reason: 'Stop held on the board')));
      expect(r.message, (exampleBody('commands.stop.409-already-stopped')! as Map)['error']);
    });
  });

  group('refusing to send while the screen is not live', () {
    test('Skip is not sent, and nothing is queued for later', () async {
      aired = PretendAired(['commands.skip']);
      level = Freshness.notLive;
      final s = sender();
      final r = await s.send(s.press(skip()));
      expect(r.result, isA<ApiNotSent<Object?>>());
      expect(r.message, 'Not sent: the display is not live.');
      level = Freshness.live;
      await settle();
      expect(aired.sent, isEmpty, reason: 'a command that could not be sent is never sent later');
    });

    test('a Try again after no answer is not sent either once the display is not live',
        () async {
      aired = PretendAired([null]);
      final s = sender();
      final first = await afterDeadline(s.send(s.press(skip())));
      level = Freshness.longGone;
      final again = await s.tryAgain(first);
      expect(again.result, isA<ApiNotSent<Object?>>());
      expect(aired.sent, hasLength(1));
    });

    test('Stop and Back to log are still sent', () async {
      aired = PretendAired(['commands.stop', 'commands.resume']);
      level = Freshness.notLive;
      final s = sender();
      expect((await s.send(s.press(CommandRequest.stop(reason: 'Stop held')))).accepted, isTrue);
      expect((await s.send(s.press(CommandRequest.resume(reason: 'Back to log')))).accepted,
          isTrue);
    });

    test('signed out: nothing is sent', () async {
      aired = PretendAired(['commands.stop']);
      level = Freshness.signedOut;
      final s = sender();
      final r = await s.send(s.press(CommandRequest.stop(reason: 'Stop held')));
      expect(r.result, isA<ApiNotSent<Object?>>());
      expect(aired.sent, isEmpty);
    });
  });

  group('the body', () {
    test('"source": "app" only to an Aired that lists roles', () async {
      aired = PretendAired(['commands.stop', 'commands.stop']);
      final s = sender();
      await s.send(s.press(CommandRequest.stop(reason: 'Stop held')));
      roles = false;
      await s.send(s.press(CommandRequest.stop(reason: 'Stop held')));
      expect(aired.sent[0]['source'], 'app');
      expect(aired.sent[1].containsKey('source'), isFalse);
    });

    test('who is sent only when given; reload_log without a date sends no date', () async {
      aired = PretendAired(['commands.reload-log']);
      final s = sender();
      await s.send(s.press(CommandRequest.reloadLog(reason: 'Reload pressed')));
      expect(aired.sent.single.containsKey('who'), isFalse);
      expect(aired.sent.single.containsKey('date'), isFalse);
      expect(aired.sent.single['command'], 'reload_log');
    });

    test('a reason Aired would refuse is not sent', () async {
      aired = PretendAired([]);
      final s = sender();
      final r = await s.send(s.press(CommandRequest.stop(reason: 'two\nlines')));
      expect(r.result, isA<ApiNotSent<Object?>>());
      final empty = await s.send(s.press(CommandRequest.stop(reason: '')));
      expect(empty.result, isA<ApiNotSent<Object?>>());
      expect(aired.sent, isEmpty);
    });
  });

  group('a hold-to-confirm needs one pointer held inside the button for the whole time', () {
    late FakeClock clock;
    late HoldToConfirm hold;
    setUp(() {
      clock = FakeClock();
      hold = HoldToConfirm(clock);
    });

    test('one finger held for 1 s confirms, once', () {
      hold.pointerDown(1);
      clock.advanceMs(999);
      expect(hold.tick(), isFalse);
      expect(hold.progress, closeTo(0.999, 0.001));
      clock.advanceMs(1);
      expect(hold.tick(), isTrue);
      expect(hold.tick(), isFalse);
      expect(hold.pointerUp(1), isFalse, reason: 'already confirmed by the tick');
    });

    test('lifting early does nothing', () {
      hold.pointerDown(1);
      clock.advanceMs(500);
      expect(hold.pointerUp(1), isFalse);
      clock.advanceMs(1000);
      expect(hold.tick(), isFalse);
    });

    test('a second finger or a palm cancels', () {
      hold.pointerDown(1);
      clock.advanceMs(300);
      hold.pointerDown(2);
      clock.advanceMs(1000);
      expect(hold.tick(), isFalse);
      expect(hold.pointerUp(1), isFalse);
    });

    test('sliding off cancels', () {
      hold.pointerDown(1);
      clock.advanceMs(300);
      hold.pointerMove(1, inside: false);
      clock.advanceMs(1000);
      expect(hold.tick(), isFalse);
    });

    test('a key held down never counts', () {
      for (var i = 0; i < 50; i++) {
        expect(hold.key(), isFalse);
        clock.advanceMs(100);
      }
      expect(hold.tick(), isFalse);
    });
  });
}
