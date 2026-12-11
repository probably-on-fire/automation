// Fix round 2, the live status: a silent connection is reopened with the backoff, not
// every 5 s for ever (N6); on the station PC, a 401 re-reads the key and asks once more
// before signing out (N8); the connection reports interruptions to the command sender,
// the screen going live or not live included (N2). On the test clock.

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/interruption.dart';
import 'package:aired_app/core/live/live_connection.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

Object? get onAirMessage => example('ws.status.on-air')['message'];

void main() {
  late FakeClock clock;
  late List<FakeLiveSocket> sockets;
  late Future<ApiResult<Object?>> Function() probe;
  late List<Interruption> told;

  LiveConnection connection({AiredApiClient? client, bool onStationPc = false}) {
    final c = LiveConnection(
      station: 'wxyz-fm',
      address: const AiredAddress('127.0.0.1'),
      key: () async => 'b' * 64,
      open: (uri, key) async {
        final s = FakeLiveSocket();
        sockets.add(s);
        return s;
      },
      probe: () => probe(),
      clock: clock,
      scheduler: clock,
      wallClock: clock.wall,
      client: client,
      onStationPc: onStationPc,
    )..addInterruptionListener(told.add);
    return c;
  }

  setUp(() {
    clock = FakeClock();
    sockets = [];
    told = [];
    probe = () async => const ApiOk<Object?>(null);
  });

  group('N6: an Aired that accepts sockets but sends nothing', () {
    test('is reopened with the backoff: 1 s, 2 s, 4 s … after each 5 s of silence', () async {
      final c = connection()..start();
      await settle();
      final opensAt = <int>[0];
      for (var s = 1; s <= 60; s++) {
        clock.advanceMs(1000);
        await settle();
        if (sockets.length > opensAt.length) opensAt.add(s);
      }
      // 5 s silent, then 1 s wait; 5 s silent, then 2 s; then 4 s; then 8 s; then 10 s.
      expect(opensAt, [0, 6, 13, 22, 35, 50]);
      await c.dispose();
    });

    test('a good message resets the backoff', () async {
      final c = connection()..start();
      await settle();
      clock.advance(const Duration(seconds: 6));
      await settle();
      expect(sockets, hasLength(2));
      sockets.last.send(onAirMessage);
      await settle();
      clock.advance(const Duration(seconds: 6));
      await settle();
      expect(sockets, hasLength(3), reason: '5 s silent, then 1 s again');
      await c.dispose();
    });

    test('Try now still opens at once', () async {
      final c = connection()..start();
      await settle();
      clock.advance(const Duration(seconds: 5));
      await settle();
      expect(sockets, hasLength(1));
      c.tryNow();
      await settle();
      expect(sockets, hasLength(2));
      await c.dispose();
    });
  });

  group('N8: on the station PC, a 401 re-reads the key before signing out', () {
    AiredApiClient client(int Function() status) => AiredApiClient(
          address: const AiredAddress('127.0.0.1'),
          key: () async => 'b' * 64,
          httpClient: MockClient((_) async => http.Response('{"error":"No."}', status())),
          clock: clock,
          scheduler: clock,
        );

    test('the new key is good: not signed out, and the connection opens again', () async {
      // The first request used the key from before Aired restarted (401); the probe reads
      // the new key file and is accepted.
      final answers = [401, 200];
      final api = client(() => answers.removeAt(0));
      probe = () => api.stations();
      final c = connection(client: api, onStationPc: true)..start();
      await settle();
      sockets.single.send(onAirMessage);
      await settle();
      await api.alarms('wxyz-fm');
      await settle();
      expect(c.freshness.level, isNot(Freshness.signedOut));
      expect(sockets, hasLength(2));
      await c.dispose();
    });

    test('refused again: signed out', () async {
      final api = client(() => 401);
      probe = () => api.stations();
      final c = connection(client: api, onStationPc: true)..start();
      await settle();
      await api.alarms('wxyz-fm');
      await settle();
      expect(c.freshness.level, Freshness.signedOut);
      await c.dispose();
    });

    test('elsewhere (a paired screen), the first 401 signs out', () async {
      final api = client(() => 401);
      var probes = 0;
      probe = () async {
        probes++;
        return const ApiOk<Object?>(null);
      };
      final c = connection(client: api)..start();
      await settle();
      await api.alarms('wxyz-fm');
      expect(c.freshness.level, Freshness.signedOut);
      expect(probes, 0);
      await c.dispose();
    });
  });

  group('N2: interruptions are reported', () {
    test('live, then not live, then live: two staleness changes', () async {
      final c = connection()..start();
      await settle();
      sockets.single.send(onAirMessage);
      await settle();
      expect(c.freshness.level, Freshness.live);
      clock.advanceMs(3500);
      await settle();
      expect(told, [Interruption.stalenessChanged, Interruption.stalenessChanged]);
      sockets.last.send(onAirMessage);
      await settle();
      expect(told, hasLength(3));
      await c.dispose();
    });

    test('suspend, resume and a clock jump', () async {
      final c = connection()..start();
      await settle();
      c
        ..suspended()
        ..resumed();
      clock.sleep(const Duration(minutes: 1));
      c.freshness;
      expect(told.where((t) => t == Interruption.suspended), hasLength(2));
      expect(told, contains(Interruption.clockJump));
      await c.dispose();
    });
  });
}
