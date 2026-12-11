// The API client: one sealed result for every outcome, Aired's sentences shown as they
// are, timeouts, and never a throw to the screen.

import 'dart:async';
import 'dart:convert';

import 'package:aired_app/core/api/abilities.dart';
import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/answer_times.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

http.Response fromExample(String name) => http.Response(
      jsonEncode(exampleBody(name)),
      exampleStatus(name),
      headers: {'content-type': 'application/json'},
    );

void main() {
  final requests = <http.BaseRequest>[];
  late Map<String, String> routes;

  AiredApiClient client({
    Duration timeout = const Duration(seconds: 10),
    KeySource? key,
    http.Client? httpClient,
    FakeClock? clock,
  }) =>
      AiredApiClient(
        address: const AiredAddress('192.168.1.5'),
        key: key ?? () async => 'a' * 64,
        timeout: timeout,
        clock: clock,
        scheduler: clock,
        httpClient: httpClient ??
            MockClient((r) async {
              requests.add(r);
              final name = routes[r.url.path + (r.url.hasQuery ? '?${r.url.query}' : '')];
              if (name == null) return fromExample('error.404.no-such-route');
              return fromExample(name);
            }),
      );

  setUp(() {
    requests.clear();
    routes = {};
  });

  test('reads a status, sending the key as a Bearer header to the right address', () async {
    routes = {'/api/v1/stations/wxyz-fm/status': 'status.on-air'};
    final r = await client().status('wxyz-fm');
    expect(r, isA<ApiOk<StationStatus>>());
    expect((r as ApiOk<StationStatus>).value.now!.itemId, 's0412');
    expect(requests.single.headers['Authorization'], 'Bearer ${'a' * 64}');
    expect(requests.single.url.toString(), 'http://192.168.1.5:8787/api/v1/stations/wxyz-fm/status');
  });

  test('the log, what aired, alarms, history and audit', () async {
    routes = {
      '/api/v1/stations/wxyz-fm/log?date=2026-12-11': 'log.get',
      '/api/v1/stations/wxyz-fm/aired?date=2026-12-11': 'aired.get',
      '/api/v1/stations/wxyz-fm/aired': 'aired.get',
      '/api/v1/stations/wxyz-fm/alarms': 'alarms.active',
      '/api/v1/stations/wxyz-fm/alarms?history=1': 'alarms.history',
      '/api/v1/stations/wxyz-fm/audit': 'audit.get',
      '/api/v1/stations': 'stations.list',
    };
    final c = client();
    expect(await c.log('wxyz-fm', '2026-12-11'), isA<ApiOk<Object?>>());
    expect(await c.aired('wxyz-fm', date: '2026-12-11'), isA<ApiOk<Object?>>());
    expect(await c.aired('wxyz-fm'), isA<ApiOk<Object?>>());
    expect(await c.alarms('wxyz-fm'), isA<ApiOk<Object?>>());
    expect(await c.alarmHistory('wxyz-fm'), isA<ApiOk<Object?>>());
    expect(await c.audit('wxyz-fm'), isA<ApiOk<Object?>>());
    final stations = await c.stations();
    expect((stations as ApiOk<List<String>>).value, ['wxyz-fm', 'kabc-am']);
  });

  group('every error shape maps to one result, with Aired\'s own sentence', () {
    final cases = <String, Type>{
      'error.400.bad-query': ApiRefused<Object?>,
      'error.401.no-token': ApiSignedOut<Object?>,
      'error.403.not-allowed': ApiRefused<Object?>,
      'error.404.no-such-station': ApiRefused<Object?>,
      'error.405.wrong-method': ApiRefused<Object?>,
      'error.413.body-too-large': ApiRefused<Object?>,
      'error.421.wrong-host': ApiRefused<Object?>,
      'error.501.not-built': ApiRefused<Object?>,
      'error.503.busy': ApiBusy<Object?>,
      'status.503.stale': ApiBusy<Object?>,
      'commands.500-failed-part-way': ApiFailed<Object?>,
    };
    for (final MapEntry(key: name, value: type) in cases.entries) {
      test(name, () async {
        routes = {'/api/v1/stations/wxyz-fm/status': name};
        final r = await client().status('wxyz-fm');
        expect(r.runtimeType.toString().split('<').first, type.toString().split('<').first);
        if (r is! ApiSignedOut) {
          expect(r.message, (exampleBody(name)! as Map)['error']);
        }
      });
    }

    test('a refusal keeps its code and extra fields', () async {
      routes = {'/api/v1/stations/wxyz-fm/status': 'error.403.not-allowed'};
      final r = await client().status('wxyz-fm') as ApiRefused<StationStatus>;
      expect(r.status, 403);
      expect(r.code, 'not_allowed');
      expect(r.body!.needs, 'air');
    });

    test('an error with no readable body still has a plain sentence', () async {
      final c = client(httpClient: MockClient((_) async => http.Response('<html>', 418)));
      final r = await c.status('wxyz-fm');
      expect(r, isA<ApiRefused<Object?>>());
      expect(r.message, 'Aired refused this (HTTP 418) and gave no reason.');
    });
  });

  group('never throws to the screen', () {
    test('a connection that cannot be made', () async {
      final c = client(httpClient: MockClient((_) async => throw http.ClientException('refused')));
      final r = await c.status('wxyz-fm');
      expect(r, isA<ApiNoAnswer<Object?>>());
      expect((r as ApiNoAnswer).kind, NoAnswerKind.connectionFailed);
      expect(r.message, startsWith("Can't reach Aired at 192.168.1.5:8787."));
      expect(r.done, isFalse);
    });

    test('no answer within the timeout (10 s, on the test clock)', () async {
      final clock = FakeClock();
      final c = client(
        clock: clock,
        httpClient: MockClient((_) => Completer<http.Response>().future),
      );
      expect(c.timeout, const Duration(seconds: 10));
      ApiResult<StationStatus>? r;
      unawaited(c.status('wxyz-fm').then((v) => r = v));
      await settle();
      clock.advanceMs(9999);
      await settle();
      expect(r, isNull, reason: 'still waiting just before 10 s');
      clock.advanceMs(1);
      await settle();
      expect((r! as ApiNoAnswer).kind, NoAnswerKind.timedOut);
    });

    test('an answer that is not JSON', () async {
      final c = client(httpClient: MockClient((_) async => http.Response('not json', 200)));
      final r = await c.status('wxyz-fm');
      expect(r, isA<ApiUnreadable<Object?>>());
      expect(r.message, contains('could not be read'));
    });

    test('an answer of the wrong shape', () async {
      final c = client(
        httpClient: MockClient((_) async => http.Response('{"station": 5, "time": null}', 200)),
      );
      final r = await c.status('wxyz-fm') as ApiUnreadable<StationStatus>;
      expect(r.problem, 'status.station: expected text, got a whole number');
    });

    test('no key to send: nothing is sent, and the reason is said', () async {
      final r = await client(key: () async => throw const KeyUnavailable('No key yet.'))
          .status('wxyz-fm');
      expect(r, isA<ApiNotSent<Object?>>());
      expect(r.message, 'No key yet.');
      expect(requests, isEmpty);
    });

    test('a station id or date Aired would refuse is not sent', () async {
      final c = client();
      expect(await c.status('WXYZ FM'), isA<ApiNotSent<Object?>>());
      expect(await c.log('wxyz-fm', '11-12-2026'), isA<ApiNotSent<Object?>>());
      expect(await c.postCommand('../x', {}), isA<ApiNotSent<Object?>>());
      expect(requests, isEmpty);
    });
  });

  group('finding out what an Aired can do (contract 4)', () {
    test('an Aired of contract 2 answers /me', () async {
      routes = {'/api/v1/me': 'me.screen'};
      final r = await client().discover() as ApiOk<AiredAbilities>;
      expect(r.value.generation, AiredGeneration.contract2);
      expect(r.value.has('roles'), isTrue);
      expect(r.value.has('live'), isFalse);
      expect(r.value.rightsOn('wxyz-fm'), {'look', 'air'});
      expect(r.value.rightsOn('kabc-am'), isEmpty);
      expect(r.value.newerThanApp, isFalse);
    });

    test('no /me but a /system: Plan 4', () async {
      routes = {'/api/v1/system': 'system.get'};
      final r = await client().discover() as ApiOk<AiredAbilities>;
      expect(r.value.generation, AiredGeneration.plan4);
      expect(r.value.capabilities, AiredAbilities.plan4Capabilities);
      expect(r.value.mayLabelSourceApp, isFalse);
      expect(r.value.rightsOn('wxyz-fm'), {'look', 'air', 'log', 'admin'});
    });

    test('neither: as built today', () async {
      final r = await client().discover() as ApiOk<AiredAbilities>;
      expect(r.value.generation, AiredGeneration.asBuilt);
      expect(r.value.capabilities, isEmpty);
      expect(r.value.hasShortEvents, isFalse);
    });

    test('a 401 at any step: signed out', () async {
      routes = {'/api/v1/me': 'error.401.no-token'};
      expect(await client().discover(), isA<ApiSignedOut<AiredAbilities>>());
    });

    test('an Aired newer than this app says so', () async {
      final me = Map<String, Object?>.of(exampleBody('me.person-key')! as Map<String, Object?>)
        ..['contract'] = 3;
      final c = client(httpClient: MockClient((_) async => http.Response(jsonEncode(me), 200)));
      final r = await c.discover() as ApiOk<AiredAbilities>;
      expect(r.value.newerThanApp, isTrue);
    });
  });

  group('slow answers (contract 8.6)', () {
    test('the last three over 1.5 s: slow; one quick one clears it', () {
      final t = AnswerTimes();
      for (var i = 0; i < 3; i++) {
        t.record(const Duration(milliseconds: 1600));
      }
      expect(t.slow, isTrue);
      t.record(const Duration(milliseconds: 200));
      expect(t.slow, isFalse);
    });

    test('the client measures each answer on its steady clock', () async {
      final clock = FakeClock();
      final c = client(
        clock: clock,
        httpClient: MockClient((_) async {
          clock.advanceMs(1600);
          return fromExample('status.on-air');
        }),
      );
      for (var i = 0; i < 3; i++) {
        await c.status('wxyz-fm');
      }
      expect(c.answerTimes.slow, isTrue);
    });
  });

  group('addresses', () {
    test('what a person types', () {
      expect(AiredAddress.tryParse('192.168.1.5')!.text, '192.168.1.5:8787');
      expect(AiredAddress.tryParse(' 10.0.0.2:9000 ')!.port, 9000);
      expect(AiredAddress.tryParse('localhost')!.host, 'localhost');
      expect(AiredAddress.tryParse('[::1]:8787')!.text, '[::1]:8787');
      expect(AiredAddress.tryParse('studio-pc'), isNull, reason: 'Aired refuses names');
      expect(AiredAddress.tryParse('300.1.1.1'), isNull);
      expect(AiredAddress.tryParse('10.0.0.2:0'), isNull);
    });

    test('the live status and the safe board', () {
      const a = AiredAddress('127.0.0.1');
      expect(a.ws('/api/v1/stations/x/events', 'rate=1&short=1').toString(),
          'ws://127.0.0.1:8787/api/v1/stations/x/events?rate=1&short=1');
      expect(a.safeBoard, 'http://127.0.0.1:8787/');
    });
  });
}
