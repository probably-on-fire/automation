// Fix round 1, the API client: a request that times out is aborted, not just abandoned
// (review C1); any 401 is reported (I7); nothing throws to a screen (M5); an Aired with
// R1's stubs is discovered (M6). All on the test clock.

import 'dart:async';
import 'dart:convert';

import 'package:aired_app/core/api/abilities.dart';
import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/api/http_client.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/io_client.dart';
import 'package:http/testing.dart';

import '../fakes.dart';

/// An HTTP client that never answers by itself, and reports how each request was ended.
class HangingClient extends http.BaseClient {
  final List<http.BaseRequest> requests = [];
  final List<String> events = [];

  /// When set, answers this long after the request was aborted (a late answer).
  http.StreamedResponse? lateAnswer;

  @override
  Future<http.StreamedResponse> send(http.BaseRequest request) {
    requests.add(request);
    final done = Completer<http.StreamedResponse>();
    if (request case http.Abortable(:final abortTrigger?)) {
      unawaited(abortTrigger.then((_) {
        events.add('aborted');
        final late = lateAnswer;
        if (late != null) {
          done.complete(late);
        } else {
          done.completeError(http.RequestAbortedException(request.url));
        }
      }));
    }
    return done.future;
  }
}

http.StreamedResponse streamed(String body, int status) =>
    http.StreamedResponse(Stream.value(utf8.encode(body)), status);

void main() {
  late FakeClock clock;

  AiredApiClient client(http.Client http, {KeySource? key}) => AiredApiClient(
        address: const AiredAddress('192.168.1.5'),
        key: key ?? () async => 'a' * 64,
        httpClient: http,
        clock: clock,
        scheduler: clock,
      );

  setUp(() => clock = FakeClock());

  group('C1: a command that times out is aborted at the deadline', () {
    test('the request carries an abort trigger, which fires at 10 s and not before', () async {
      final hanging = HangingClient();
      final c = client(hanging);
      ApiResult<Object?>? result;
      unawaited(c.postCommand('wxyz-fm', {'command': 'skip'}).then((r) => result = r));
      await settle();
      expect(hanging.requests.single, isA<http.Abortable>());
      expect((hanging.requests.single as http.Abortable).abortTrigger, isNotNull);
      clock.advanceMs(9999);
      await settle();
      expect(hanging.events, isEmpty);
      expect(result, isNull);
      clock.advanceMs(1);
      await settle();
      expect(hanging.events, ['aborted'], reason: 'the exchange is ended, not just abandoned');
      expect(result, isA<ApiNoAnswer<Object?>>());
      expect((result! as ApiNoAnswer<Object?>).kind, NoAnswerKind.timedOut);
      expect(result!.message, 'Aired did not answer, so it may not have been done.');
    });

    test('an answer arriving after the deadline is not used', () async {
      final hanging = HangingClient()..lateAnswer = streamed('{"detail":"Skipped."}', 200);
      final c = client(hanging);
      final sending = c.postCommand('wxyz-fm', {'command': 'skip'});
      await settle();
      clock.advance(const Duration(seconds: 10));
      final r = await sending;
      expect(r, isA<ApiNoAnswer<Object?>>(),
          reason: 'the person was told it may not have been done; only a same-id repeat asks');
    });

    test('an answer in time cancels the deadline', () async {
      final c = client(MockClient((_) async => http.Response(jsonEncode(exampleBody('status.on-air')), 200)));
      final r = await c.status('wxyz-fm');
      expect(r, isA<ApiOk<StationStatus>>());
      expect(clock.pending, 0);
    });

    test('installed apps connect with a timeout shorter than the 10 s deadline', () {
      expect(connectTimeout, lessThan(const Duration(seconds: 10)));
      final made = createAiredHttpClient();
      expect(made, isA<IOClient>());
      made.close();
    });
  });

  group('I7: any 401 from any request is reported', () {
    test('a reading route and a command both tell the listener', () async {
      final c = client(MockClient((_) async => http.Response('{"error":"Not signed in."}', 401)));
      var told = 0;
      void listener() => told++;
      c.addSignedOutListener(listener);
      await c.alarms('wxyz-fm');
      await c.postCommand('wxyz-fm', {'command': 'stop'});
      expect(told, 2);
      c.removeSignedOutListener(listener);
      await c.audit('wxyz-fm');
      expect(told, 2);
    });

    test('other answers do not', () async {
      final c = client(MockClient((_) async => http.Response('{"error":"No."}', 403)));
      var told = 0;
      c.addSignedOutListener(() => told++);
      await c.alarms('wxyz-fm');
      expect(told, 0);
    });
  });

  group('M5: never throws to a screen', () {
    test('the key source failing in any way (a keychain error) sends nothing', () async {
      var asked = 0;
      final http0 = MockClient((_) async {
        asked++;
        return http.Response('{}', 200);
      });
      for (final Future<String> Function() failing in [
        () async => throw PlatformException(code: 'keychain', message: 'locked'),
        () async => throw StateError('damaged keystore'),
      ]) {
        final r = await client(http0, key: failing).status('wxyz-fm');
        expect(r, isA<ApiNotSent<Object?>>());
        expect(r.message, isNot(contains('keychain')));
      }
      expect(asked, 0);
    });

    test('a command with a value JSON cannot carry is not sent', () async {
      var asked = 0;
      final c = client(MockClient((_) async {
        asked++;
        return http.Response('{}', 200);
      }));
      final r = await c.postCommand('wxyz-fm', {'command': 'x', 'at': DateTime(2026)});
      expect(r, isA<ApiNotSent<Object?>>());
      expect(asked, 0);
    });

    test('the HTTP client throwing an Error is "no answer", not a crash', () async {
      final c = client(MockClient((_) async => throw StateError('closed')));
      expect(await c.status('wxyz-fm'), isA<ApiNoAnswer<Object?>>());
    });
  });

  group('M6: an Aired with the routes stubbed (501 not_built) is discovered', () {
    test('/me 501 not_built is read like 404: /system is asked next', () async {
      final asked = <String>[];
      final c = client(MockClient((r) async {
        asked.add(r.url.path);
        if (r.url.path == '/api/v1/me') {
          return http.Response(jsonEncode(exampleBody('error.501.not-built')), 501);
        }
        return http.Response(jsonEncode(exampleBody('system.get')), 200);
      }));
      final r = await c.discover();
      expect(asked, ['/api/v1/me', '/api/v1/system']);
      expect((r as ApiOk<AiredAbilities>).value.generation, AiredGeneration.plan4);
    });

    test('a 501 with another code is not', () async {
      final c = client(MockClient((_) async => http.Response('{"error":"No.","code":"x"}', 501)));
      expect(await c.discover(), isA<ApiRefused<AiredAbilities>>());
    });
  });
}
