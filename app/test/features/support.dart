// What the tests of the first slice's screens share: a pretend Aired (no network: an
// `http` MockClient and live sockets fed by hand), a clock that moves only when told, and
// a host that shows one screen at a chosen size.

import 'dart:async';
import 'dart:convert';

import 'package:aired_app/core/api/abilities.dart';
import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/live_socket.dart';
import 'package:aired_app/features/board/board_controller.dart';
import 'package:aired_app/features/board/station_session.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../core/fakes.dart';

export '../core/fakes.dart';

/// A pretend Aired for one station.
class PretendStation {
  PretendStation({this.onStationPc = false, this.deviceClockWrongBy = Duration.zero}) {
    client = AiredApiClient(
      address: address,
      key: () async => 'b' * 64,
      httpClient: httpClient,
      clock: clock,
      scheduler: clock,
    );
    session = StationSession.forStation(
      address: address,
      client: client,
      key: () async => 'b' * 64,
      station: 'wxyz-fm',
      stationName: 'WXYZ-FM',
      abilities: const AiredAbilities(
        generation: AiredGeneration.contract2,
        capabilities: {'roles', 'alarm_parts'},
      ),
      clock: clock,
      scheduler: clock,
      wallClock: () => clock.wall().add(deviceClockWrongBy),
      onStationPc: onStationPc,
      openSocket: openSocket,
    );
    controller = BoardController(session);
  }

  static const AiredAddress address = AiredAddress('192.168.1.5');
  final bool onStationPc;

  /// How far the device's own clock is from the fake one (which is itself hours away
  /// from the station's time in the examples).
  final Duration deviceClockWrongBy;
  final FakeClock clock = FakeClock();
  final List<FakeLiveSocket> sockets = [];
  bool reachable = true;

  /// The examples that answer the next commands, in order. `null` never answers;
  /// `'connection-fails'` is a refused connection.
  final List<String?> commandAnswers = [];

  /// Every command body Aired was sent.
  final List<Map<String, Object?>> commands = [];

  /// Every GET path asked for.
  final List<String> gets = [];

  /// The example that answers each GET, by the end of its path.
  final Map<String, String> getAnswers = {
    '/me': 'me.screen',
    '/stations': 'stations.list',
    '/audit': 'audit.get',
    '/alarms?history=1': 'alarms.history',
    '/alarms': 'alarms.active',
    '/aired': 'aired.get',
  };

  /// A whole body that answers a GET instead of an example, by the end of its path.
  final Map<String, Object?> getBodies = {};

  /// Audit lines put in front of the example's (newest last), to make a request "found".
  final List<Map<String, Object?>> auditExtra = [];

  /// The pretend Aired's HTTP side and live status, for a session made elsewhere (the shell).
  late final http.Client httpClient = MockClient(_answer);
  final List<Uri> opened = [];
  Future<LiveSocket> openSocket(Uri uri, String key) async {
    opened.add(uri);
    if (!reachable) throw Exception('refused');
    final s = FakeLiveSocket();
    sockets.add(s);
    return s;
  }

  late final AiredApiClient client;
  late final StationSession session;
  late final BoardController controller;

  Freshness get level => session.connection.freshness.level;

  Future<http.Response> _answer(http.Request request) async {
    if (request.method == 'POST') {
      commands.add(jsonDecode(request.body) as Map<String, Object?>);
      final name = commandAnswers.isEmpty ? 'commands.skip' : commandAnswers.removeAt(0);
      if (name == null) return Completer<http.Response>().future;
      if (name == 'connection-fails') throw http.ClientException('connection refused');
      return _json(exampleBody(name), exampleStatus(name));
    }
    final path = request.url.path;
    gets.add(path);
    final asked = request.url.hasQuery ? '$path?${request.url.query}' : path;
    for (final end in getBodies.keys) {
      if (asked.endsWith(end)) return _json(getBodies[end], 200);
    }
    for (final end in getAnswers.keys) {
      if (asked.endsWith(end)) {
        final name = getAnswers[end]!;
        if (name == 'connection-fails') throw http.ClientException('connection refused');
        var body = exampleBody(name);
        if (end == '/audit' && auditExtra.isNotEmpty) {
          final lines = (body! as Map<String, Object?>)['audit']! as List<Object?>;
          body = {
            'audit': [...lines, ...auditExtra],
          };
        }
        return _json(body, exampleStatus(name));
      }
    }
    return _json(exampleBody('error.404.no-such-route'), 404);
  }

  http.Response _json(Object? body, int status) => http.Response.bytes(
        utf8.encode(jsonEncode(body)),
        status,
        headers: {'content-type': 'application/json'},
      );

  /// Opens the live status (nothing has come from Aired yet: the display is "starting").
  Future<void> start(WidgetTester tester) async {
    session.connection.start();
    await tester.pump();
  }

  /// Aired sends [status] on the live connection.
  Future<void> send(WidgetTester tester, Object? status) async {
    sockets.last.send(status);
    await tester.pump();
    await tester.pump();
  }

  /// Opens the live status and sends the named status example: the display is live.
  Future<void> live(WidgetTester tester, [String name = 'ws.status.on-air']) async {
    await start(tester);
    await send(tester, statusBody(name));
  }

  /// Time passes with nothing from Aired.
  Future<void> pass(WidgetTester tester, Duration time) async {
    clock.advance(time);
    await tester.pump();
    await tester.pump();
  }

  /// The connection drops and cannot be opened again.
  Future<void> drop(WidgetTester tester) async {
    reachable = false;
    await sockets.last.drop();
    await tester.pump();
    await tester.pump();
  }

  Future<void> close() async {
    controller.dispose();
    await session.close();
  }
}

/// The body of a status example: an HTTP `status.*` file or a live `ws.status.*` one.
Map<String, Object?> statusBody(String name, [Map<String, Object?> changes = const {}]) =>
    statusWith(name, changes);

/// The `ws_message` of step [step] of a scenario file.
Map<String, Object?> scenarioStatus(String name, int step) {
  final steps = example(name)['steps']! as List<Object?>;
  return (steps[step]! as Map<String, Object?>)['ws_message']! as Map<String, Object?>;
}

/// Shows [screen] alone on a surface of [size], inside the look, with the text size set.
Future<void> pumpScreen(
  WidgetTester tester,
  Widget screen, {
  Size size = const Size(1280, 800),
  double textScale = 1,
  bool phone = false,
}) async {
  await tester.binding.setSurfaceSize(size);
  addTearDown(() => tester.binding.setSurfaceSize(null));
  await tester.pumpWidget(
    WidgetsApp(
      color: const Color(0xFF000000),
      builder: (context, _) => MediaQuery(
        data: MediaQuery.of(context).copyWith(textScaler: TextScaler.linear(textScale)),
        child: AiredTheme(
          look: AiredLook.of(AiredLookKind.dark, phone: phone),
          child: screen,
        ),
      ),
    ),
  );
}

/// The button whose label is [label] (a `BigButton` or the hold button).
Finder button(String label) => find.ancestor(
      of: find.text(label),
      matching: find.byType(ButtonBox),
    );

/// Whether the button labelled [label] can be pressed.
bool isOn(WidgetTester tester, String label) =>
    !tester.widget<ButtonBox>(button(label).first).off;
