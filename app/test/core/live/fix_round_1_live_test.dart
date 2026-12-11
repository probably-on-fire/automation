// Fix round 1, the live status: suspend and resume, and the clocks jumping, make the screen
// not live at once (review I2); an open but silent connection is replaced, and Try now works
// on it (I3); at most one connection whatever the order of events (I4); an impossible
// age_ms is refused (I5); a 401 from any request signs the screen out (I7); a 404 from the
// probe asks for discovery again (M9). All on the test clock.

import 'dart:async';

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/json/json_fields.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/live_connection.dart';
import 'package:aired_app/core/live/live_socket.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

Object? get onAirMessage => example('ws.status.on-air')['message'];

void main() {
  late FakeClock clock;
  late List<FakeLiveSocket> sockets;
  late List<Completer<LiveSocket>> pendingOpens;
  late bool holdOpens;
  late bool reachable;
  late Future<ApiResult<Object?>> Function() probe;
  late int rediscovered;

  LiveConnection connection({AiredApiClient? client}) => LiveConnection(
        station: 'wxyz-fm',
        address: const AiredAddress('192.168.1.5'),
        key: () async => 'b' * 64,
        open: (uri, key) async {
          if (holdOpens) {
            final c = Completer<LiveSocket>();
            pendingOpens.add(c);
            return c.future;
          }
          if (!reachable) throw Exception('refused');
          final s = FakeLiveSocket();
          sockets.add(s);
          return s;
        },
        probe: () => probe(),
        clock: clock,
        scheduler: clock,
        wallClock: clock.wall,
        client: client,
        onRediscover: () => rediscovered++,
      );

  /// Live: connected, and one fresh status in.
  Future<LiveConnection> live() async {
    final c = connection()..start();
    await settle();
    sockets.last.send(onAirMessage);
    await settle();
    expect(c.freshness.level, Freshness.live);
    return c;
  }

  List<FakeLiveSocket> open() => [for (final s in sockets) if (!s.closed) s];

  setUp(() {
    clock = FakeClock();
    sockets = [];
    pendingOpens = [];
    holdOpens = false;
    reachable = true;
    rediscovered = 0;
    probe = () async => const ApiNoAnswer(NoAnswerKind.connectionFailed,
        address: '192.168.1.5:8787', forCommand: false);
  });

  group('I2: suspend and resume', () {
    test('suspended: not live at once, the connection closed, nothing tried', () async {
      final c = await live();
      c.suspended();
      expect(c.freshness.level, Freshness.notLive);
      await settle();
      expect(open(), isEmpty);
      clock.advance(const Duration(seconds: 30));
      await settle();
      expect(sockets, hasLength(1), reason: 'no tries while in the background');
      await c.dispose();
    });

    test('resumed: a new connection at once, and still not live until a fresh status',
        () async {
      final c = await live();
      c.suspended();
      // The steady clock did not count the time asleep.
      clock.sleep(const Duration(minutes: 20));
      c.resumed();
      await settle();
      expect(open(), hasLength(1));
      expect(sockets, hasLength(2));
      expect(c.freshness.level, isNot(Freshness.live));
      expect(c.freshness.level, isNot(Freshness.slow));
      sockets.last.send(onAirMessage);
      await settle();
      expect(c.freshness.level, Freshness.live);
      await c.dispose();
    });

    test('resumed without a suspend first (an app killed in the background): the same',
        () async {
      final c = await live();
      c.resumed();
      expect(c.freshness.level, Freshness.notLive);
      await settle();
      expect(open(), hasLength(1));
      await c.dispose();
    });
  });

  group('I2: the wall clock jumping against the steady clock', () {
    test('a sleep the app was not told about: not live at once, and a new connection',
        () async {
      final c = await live();
      clock.sleep(const Duration(seconds: 30));
      expect(c.freshness.level, Freshness.notLive,
          reason: 'read straight after waking, before any tick');
      await settle();
      expect(open(), hasLength(1));
      expect(sockets, hasLength(2));
      sockets.last.send(onAirMessage);
      await settle();
      expect(c.freshness.level, Freshness.live);
      await c.dispose();
    });

    test('noticed by the 1 s tick too', () async {
      final c = await live();
      clock.sleep(const Duration(seconds: 30));
      clock.advanceMs(1000);
      await settle();
      expect(sockets, hasLength(2));
      expect(c.tracker.read(clock.elapsed).level, Freshness.notLive);
      await c.dispose();
    });

    test('a small drift is not a jump', () async {
      final c = await live();
      clock.sleep(const Duration(milliseconds: 500));
      expect(c.freshness.level, Freshness.live);
      await c.dispose();
    });

    test('the tracker alone: suspended makes it not live until a later status', () {
      final t = FreshnessTracker(createdAt: Duration.zero)..opened(Duration.zero);
      final status = StationStatus.fromJson(onAirMessage);
      t.message(status, const Duration(milliseconds: 100));
      expect(t.read(const Duration(milliseconds: 200)).level, Freshness.live);
      t.suspended(const Duration(milliseconds: 300));
      expect(t.read(const Duration(milliseconds: 300)).level, Freshness.notLive);
      t.message(status, const Duration(milliseconds: 400));
      expect(t.read(const Duration(milliseconds: 500)).level, Freshness.live);
    });
  });

  group('I3: an open connection that goes silent', () {
    test('is closed and opened again after 5 s with nothing heard', () async {
      final c = await live();
      clock.advanceMs(3001);
      await settle();
      expect(c.freshness.level, Freshness.notLive);
      expect(sockets, hasLength(1));
      clock.advanceMs(1999); // 5 s of silence
      await settle();
      expect(sockets.first.closed, isTrue);
      expect(sockets, hasLength(1), reason: 'reopened after the backoff (fix round 2, N6)');
      clock.advanceMs(1000);
      await settle();
      expect(sockets, hasLength(2));
      expect(open(), hasLength(1));
      await c.dispose();
    });

    test('Try now works while the dead connection is still "open"', () async {
      final c = await live();
      clock.advanceMs(3500);
      await settle();
      expect(c.connected, isTrue);
      c.tryNow();
      await settle();
      expect(sockets.first.closed, isTrue);
      expect(sockets, hasLength(2));
      expect(open(), hasLength(1));
      await c.dispose();
    });

    test('Try now on a live connection changes nothing', () async {
      final c = await live();
      c.tryNow();
      await settle();
      expect(sockets, hasLength(1));
      await c.dispose();
    });

    test('messages keep it open', () async {
      final c = await live();
      for (var i = 0; i < 20; i++) {
        clock.advanceMs(1000);
        sockets.single.send(onAirMessage);
        await settle();
      }
      expect(sockets, hasLength(1));
      expect(c.freshness.level, Freshness.live);
      await c.dispose();
    });
  });

  group('I4: at most one connection', () {
    test('Try now while the probe is out: the probe\'s answer is ignored', () async {
      reachable = false;
      final probeAnswer = Completer<ApiResult<Object?>>();
      probe = () => probeAnswer.future;
      final c = connection()..start();
      await settle(); // the open failed; the probe is out
      reachable = true;
      c.tryNow();
      await settle();
      expect(open(), hasLength(1));
      probeAnswer.complete(const ApiNoAnswer(NoAnswerKind.connectionFailed,
          address: '192.168.1.5:8787', forCommand: false));
      await settle();
      expect(c.nextTryIn, isNull, reason: 'no retry scheduled over a good connection');
      sockets.single.send(onAirMessage);
      await settle();
      expect(c.freshness.level, Freshness.live);
      clock.advance(const Duration(seconds: 4));
      await settle();
      expect(sockets, hasLength(1), reason: 'no second connection');
      await c.dispose();
    });

    test('an open overtaken by a resume is closed and never used', () async {
      holdOpens = true;
      final c = connection()..start();
      await settle();
      c.resumed(); // a second try starts
      await settle();
      expect(pendingOpens, hasLength(2));
      final first = FakeLiveSocket();
      final second = FakeLiveSocket();
      pendingOpens[1].complete(second);
      await settle();
      pendingOpens[0].complete(first);
      await settle();
      expect(first.closed, isTrue);
      expect(second.closed, isFalse);
      second.send(onAirMessage);
      await settle();
      expect(c.freshness.level, Freshness.live);
      await c.dispose();
    });
  });

  group('I5: an impossible age_ms is refused', () {
    for (final age in [-1, -5000, StationStatus.maxAgeMs + 1]) {
      test('age_ms $age', () {
        final json = Map<String, Object?>.of(onAirMessage! as Map<String, Object?>)
          ..['age_ms'] = age;
        expect(() => StationStatus.fromJson(json), throwsA(isA<ModelError>()));
      });
    }

    test('on the live connection: not used, so never live', () async {
      final c = connection()..start();
      await settle();
      final json = Map<String, Object?>.of(onAirMessage! as Map<String, Object?>)
        ..['age_ms'] = -100000;
      sockets.single.send(json);
      await settle();
      expect(c.freshness.level, isNot(Freshness.live));
      clock.advanceMs(3500);
      expect(c.freshness.level, Freshness.notLive);
      await c.dispose();
    });
  });

  test('I7: a 401 on any request through the client signs the screen out', () async {
    final client = AiredApiClient(
      address: const AiredAddress('192.168.1.5'),
      key: () async => 'b' * 64,
      httpClient: MockClient((_) async => http.Response('{"error":"Not signed in."}', 401)),
      clock: clock,
      scheduler: clock,
    );
    final c = connection(client: client)..start();
    await settle();
    sockets.single.send(onAirMessage);
    await settle();
    expect(c.freshness.level, Freshness.live);
    await client.alarms('wxyz-fm');
    expect(c.freshness.level, Freshness.signedOut);
    await settle();
    expect(open(), isEmpty);
    clock.advance(const Duration(minutes: 1));
    await settle();
    expect(sockets, hasLength(1), reason: 'nothing tried until paired again');
    await c.dispose();
  });

  test('M9: a 404 from the probe asks for discovery again', () async {
    reachable = false;
    probe = () async => const ApiRefused(404, null);
    final c = connection()..start();
    await settle();
    expect(rediscovered, 1);
    expect(c.nextTryIn, const Duration(seconds: 1));
    await c.dispose();
  });
}
