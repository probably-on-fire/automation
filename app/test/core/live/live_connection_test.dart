// The live status connection: one per station, reconnects with backoff, Try now, signed
// out on a 401, and it feeds the one staleness state.

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_result.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/live_connection.dart';
import 'package:aired_app/core/live/live_socket.dart';
import 'package:flutter_test/flutter_test.dart';

import '../fakes.dart';

void main() {
  late FakeClock clock;
  late List<Uri> opened;
  late List<String> keys;
  late List<FakeLiveSocket> sockets;
  late bool reachable;
  late ApiResult<Object?> probeAnswer;

  LiveConnection connection({bool shortForm = false}) => LiveConnection(
        station: 'wxyz-fm',
        address: const AiredAddress('192.168.1.5'),
        key: () async => 'b' * 64,
        open: (uri, key) async {
          opened.add(uri);
          keys.add(key);
          if (!reachable) throw Exception('refused');
          final s = FakeLiveSocket();
          sockets.add(s);
          return s;
        },
        probe: () async => probeAnswer,
        clock: clock,
        scheduler: clock,
        wallClock: clock.wall,
        shortForm: shortForm,
      );

  setUp(() {
    clock = FakeClock();
    opened = [];
    keys = [];
    sockets = [];
    reachable = true;
    probeAnswer = const ApiNoAnswer(NoAnswerKind.connectionFailed,
        address: '192.168.1.5:8787', forCommand: false);
  });

  test('opens the live status of its station, and a status makes it live', () async {
    final c = connection()..start();
    await settle();
    expect(opened.single.toString(), 'ws://192.168.1.5:8787/api/v1/stations/wxyz-fm/events');
    expect(keys.single, 'b' * 64);
    expect(c.freshness.level, Freshness.starting);
    sockets.single.send(example('ws.status.on-air')['message']);
    await settle();
    expect(c.freshness.level, Freshness.live);
    expect(c.lastStatus!.now!.itemId, 's0412');
    await c.dispose();
  });

  test('the short form is asked for only when wanted', () async {
    final c = connection(shortForm: true)..start();
    await settle();
    expect(opened.single.query, 'rate=1&short=1');
    await c.dispose();
  });

  test('reconnects after 1 s, then more slowly, up to every 10 s', () async {
    reachable = false;
    final c = connection()..start();
    await settle();
    final waits = <Duration?>[];
    for (var i = 0; i < 7; i++) {
      waits.add(c.nextTryIn);
      clock.advance(c.nextTryIn!);
      await settle();
    }
    expect(waits.map((d) => d!.inSeconds), [1, 2, 4, 8, 10, 10, 10]);
    expect(opened, hasLength(8));
    expect(c.freshness.reason, NotLiveReason.cannotReach);
    await c.dispose();
  });

  test('Try now tries at once and starts the backoff again', () async {
    reachable = false;
    final c = connection()..start();
    await settle();
    clock.advance(c.nextTryIn!);
    await settle();
    clock.advance(c.nextTryIn!);
    await settle();
    expect(c.nextTryIn, const Duration(seconds: 4));
    reachable = true;
    c.tryNow();
    await settle();
    expect(opened, hasLength(4));
    expect(c.nextTryIn, isNull, reason: 'the scheduled try was cancelled');
    expect(clock.pending, 1, reason: 'only the 1 s watch tick is left');
    await c.dispose();
  });

  test('a dropped connection is not live at once, and is tried again after 1 s', () async {
    final c = connection()..start();
    await settle();
    sockets.single.send(example('ws.status.on-air')['message']);
    await settle();
    await sockets.single.drop();
    await settle();
    expect(c.freshness.level, Freshness.notLive);
    expect(c.nextTryIn, const Duration(seconds: 1));
    clock.advanceMs(1000);
    await settle();
    expect(opened, hasLength(2));
    await c.dispose();
  });

  test('a key that is no longer good: signed out, and no more tries', () async {
    reachable = false;
    probeAnswer = const ApiSignedOut(null);
    final c = connection()..start();
    await settle();
    expect(c.freshness.level, Freshness.signedOut);
    expect(c.nextTryIn, isNull);
    clock.advance(const Duration(minutes: 5));
    await settle();
    expect(opened, hasLength(1));
    reachable = true;
    c.pairedAgain();
    await settle();
    expect(opened, hasLength(2));
    await c.dispose();
  });

  test('a message that cannot be read is not used: the picture just ages', () async {
    final c = connection()..start();
    await settle();
    sockets.single.send(example('ws.status.on-air')['message']);
    await settle();
    clock.advanceMs(2000);
    sockets.single.sendText('{"station": "wxyz-fm", "time": "garbage"}');
    sockets.single.sendText('not json');
    await settle();
    expect(c.lastProblem, isNotNull);
    expect(c.freshness.level, Freshness.slow);
    clock.advanceMs(1500);
    expect(c.freshness.level, Freshness.notLive);
    await c.dispose();
  });

  test("another station's message is not used", () async {
    final c = connection()..start();
    await settle();
    final other = Map<String, Object?>.of(
        example('ws.status.on-air')['message']! as Map<String, Object?>)
      ..['station'] = 'kabc-am';
    sockets.single.send(other);
    await settle();
    expect(c.freshness.level, Freshness.starting);
    await c.dispose();
  });

  test('stop closes the connection and stops trying', () async {
    final c = connection()..start();
    await settle();
    await c.stop();
    expect(sockets.single.closed, isTrue);
    expect(clock.pending, 0);
  });

  test('the platform opener exists', () {
    expect(openLiveSocket, isNotNull);
  });
}
