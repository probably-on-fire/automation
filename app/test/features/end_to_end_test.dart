// End to end, the logic only: the real HTTP client and the real WebSocket of the app core
// against a small pretend Aired made with Dart's own `dart:io`, listening on 127.0.0.1 on a
// port the system picks. Connect, a live board, a command, the connection dropped (NOT
// LIVE, controls off), and back.

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/time/clock.dart';
import 'package:aired_app/features/board/board_controller.dart';
import 'package:aired_app/features/board/board_view.dart';
import 'package:aired_app/features/board/station_session.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

import '../core/fakes.dart';

const String key = 'c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00';

/// A pretend Aired on 127.0.0.1: `/me`, the live status of one station, and commands.
class LittleAired {
  late final HttpServer _server;
  final List<WebSocket> _sockets = [];
  final List<Map<String, Object?>> commands = [];
  final List<String> refusedKeys = [];
  Timer? _beat;

  /// While true the live status cannot be opened (the network is away).
  bool away = false;
  int opened = 0;

  int get port => _server.port;

  Future<void> start() async {
    _server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    _server.listen(_handle);
    // As Aired does: the status four times a second on every open connection.
    _beat = Timer.periodic(const Duration(milliseconds: 250), (_) => _sendStatus());
  }

  void _sendStatus() {
    final text = jsonEncode(example('ws.status.on-air')['message']);
    for (final s in _sockets) {
      s.add(text);
    }
  }

  Future<void> _handle(HttpRequest request) async {
    final path = request.uri.path;
    if (request.headers.value('authorization') != 'Bearer $key') {
      refusedKeys.add(path);
      await _json(request, 401, exampleBody('error.401.no-token'));
      return;
    }
    if (path == '/api/v1/me') {
      await _json(request, 200, exampleBody('me.screen'));
    } else if (path == '/api/v1/stations') {
      await _json(request, 200, exampleBody('stations.list'));
    } else if (path == '/api/v1/stations/wxyz-fm/events') {
      if (away) {
        request.response.statusCode = 503;
        await request.response.close();
        return;
      }
      final socket = await WebSocketTransformer.upgrade(request);
      opened++;
      _sockets.add(socket);
      socket.listen((_) {}, onDone: () => _sockets.remove(socket), onError: (_) {});
      socket.add(jsonEncode(example('ws.status.on-air')['message']));
    } else if (path == '/api/v1/stations/wxyz-fm/commands' && request.method == 'POST') {
      final body = await utf8.decoder.bind(request).join();
      commands.add(jsonDecode(body) as Map<String, Object?>);
      await _json(request, 200, exampleBody('commands.skip'));
    } else {
      await _json(request, 404, exampleBody('error.404.no-such-route'));
    }
  }

  Future<void> _json(HttpRequest request, int status, Object? body) async {
    request.response
      ..statusCode = status
      ..headers.contentType = ContentType.json
      ..write(jsonEncode(body));
    await request.response.close();
  }

  /// The network goes away: every live connection is cut and none can be opened.
  Future<void> drop() async {
    away = true;
    for (final s in List.of(_sockets)) {
      await s.close();
    }
    _sockets.clear();
  }

  bool _stopped = false;

  Future<void> stop() async {
    if (_stopped) return;
    _stopped = true;
    _beat?.cancel();
    for (final s in List.of(_sockets)) {
      await s.close();
    }
    await _server.close(force: true);
  }
}

/// Waits (briefly, in real time: this test talks over a real socket) until [test] is true.
Future<void> until(bool Function() test, String what) async {
  final watch = Stopwatch()..start();
  while (!test()) {
    if (watch.elapsed > const Duration(seconds: 8)) fail('Timed out waiting for: $what');
    await Future<void>.delayed(const Duration(milliseconds: 20));
  }
}

void main() {
  late LittleAired aired;

  setUp(() async {
    aired = LittleAired();
    await aired.start();
  });

  tearDown(() => aired.stop());

  Future<StationSession> connect({String withKey = key}) async {
    final opening = await StationSession.open(
      address: AiredAddress('127.0.0.1', port: aired.port),
      key: () async => withKey,
      clock: StopwatchClock(),
      scheduler: const TimerScheduler(),
    );
    expect(opening, isA<SessionOpened>(), reason: opening is SessionNotOpened ? opening.message : '');
    return (opening as SessionOpened).session;
  }

  test('connect, a live board, a command, the connection dropped, and back', () async {
    final session = await connect();
    final board = BoardController(session);
    addTearDown(() async {
      board.dispose();
      await session.close();
    });
    Freshness level() => session.connection.freshness.level;
    bool skipOn() => controlState(AiredControl.skip, level()).enabled;

    // Connect: Aired was asked who this key is, and its station's live status was opened.
    expect(session.station, 'wxyz-fm');
    expect(session.stationName, 'WXYZ-FM');

    // A live board: the status arrived and reads as ON AIR with the item.
    await until(() => level() == Freshness.live, 'the first status');
    final status = session.status!;
    final headline = Headline.of(status);
    expect(headline.kind, HeadlineKind.onAir);
    expect(itemTitle(headline.item!), 'Blue Sky Morning');
    expect(skipOn(), isTrue);
    expect(aired.opened, 1);

    // A command: Skip this, confirmed, through the app core's sender.
    board.askSkip();
    expect(board.question, isNotNull);
    expect(aired.commands, isEmpty, reason: 'nothing is sent before the Yes');
    await board.answerYes();
    expect(aired.commands, hasLength(1));
    final sent = aired.commands.single;
    expect(sent['command'], 'skip');
    expect(sent['item_id'], 's0412');
    expect(sent['log_date'], '2026-12-11');
    expect(sent['request_id'], isA<String>());
    expect(sent['source'], 'app');
    expect(board.result!.message, Words.airedAnswered('skipped item s0412 (Blue Sky Morning)'));
    expect(board.result!.tone, ResultTone.good);

    // The connection drops: NOT LIVE at once, and the controls that act on the picture
    // are off. A press now sends nothing.
    await aired.drop();
    await until(() => level() == Freshness.notLive, 'not live after the drop');
    expect(skipOn(), isFalse);
    expect(controlState(AiredControl.playNow, level()).enabled, isFalse);
    expect(controlState(AiredControl.stop, level()).enabled, isTrue,
        reason: 'Stop stays on: it makes things safe');
    board.askSkip();
    await board.answerYes();
    expect(aired.commands, hasLength(1), reason: 'nothing was sent while not live');
    expect(board.question?.closedLine, Words.notSentNotLive);
    board.answerNo();

    // Back: the network returns, Try now opens the live status again, and the display is
    // live only once a fresh status has arrived.
    aired.away = false;
    session.connection.tryNow();
    await until(() => level() == Freshness.live, 'live again');
    expect(aired.opened, 2);
    expect(skipOn(), isTrue);
    expect(aired.refusedKeys, isEmpty);
  });

  test('a key this Aired does not know: no session, and the words say so', () async {
    final opening = await StationSession.open(
      address: AiredAddress('127.0.0.1', port: aired.port),
      key: () async => 'd' * 64,
      clock: StopwatchClock(),
      scheduler: const TimerScheduler(),
    );
    expect(opening, isA<SessionNotOpened>());
    expect((opening as SessionNotOpened).keyRefused, isTrue);
    expect(aired.opened, 0);
  });

  test('nothing is listening: no session, and the words say where it looked', () async {
    final port = aired.port;
    await aired.stop();
    final opening = await StationSession.open(
      address: AiredAddress('127.0.0.1', port: port),
      key: () async => key,
      clock: StopwatchClock(),
      scheduler: const TimerScheduler(),
    );
    expect(opening, isA<SessionNotOpened>());
    expect((opening as SessionNotOpened).message, contains('127.0.0.1:$port'));
  });
}
