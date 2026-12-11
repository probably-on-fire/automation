import 'dart:async';

import 'package:http/http.dart' as http;

import '../../core/api/abilities.dart';
import '../../core/api/address.dart';
import '../../core/api/api_client.dart';
import '../../core/api/api_result.dart';
import '../../core/commands/command_sender.dart';
import '../../core/live/interruption.dart';
import '../../core/live/live_connection.dart';
import '../../core/live/live_socket.dart';
import '../../core/models/status.dart';
import '../../core/time/clock.dart';
import '../../words/words.dart';
import 'board_words.dart';

/// What came of trying to reach a station.
sealed class SessionOpening {
  const SessionOpening();
}

class SessionOpened extends SessionOpening {
  const SessionOpened(this.session);
  final StationSession session;
}

/// No session: [message] says why, in plain words.
class SessionNotOpened extends SessionOpening {
  const SessionNotOpened(this.message, {this.keyRefused = false});
  final String message;

  /// Aired answered 401: the key is not known.
  final bool keyRefused;
}

/// One screen's link to one station: the app core's objects for it, made once and shared by
/// every screen (contract 7: one live connection per station per screen).
///
/// - [connection] owns the one staleness state; every screen reads it.
/// - [sender] is the only way a command leaves these screens. It follows the connection's
///   interruptions, and [navigatedAway] tells it when the person leaves a screen.
class StationSession {
  StationSession._({
    required this.address,
    required this.client,
    required this.connection,
    required this.sender,
    required this.clock,
    required this.scheduler,
    required this.station,
    required this.onStationPc,
    required this._abilities,
    required this._stationName,
  });

  /// Finds out what the Aired at [address] can do with [key] (contract 4), picks its first
  /// station (one station for now), and starts the live status.
  static Future<SessionOpening> open({
    required AiredAddress address,
    required KeySource key,
    required MonotonicClock clock,
    required Scheduler scheduler,
    http.Client? httpClient,
    LiveSocketOpener openSocket = openLiveSocket,
    WallClock? wallClock,
    bool onStationPc = false,
  }) async {
    final client = AiredApiClient(
      address: address,
      key: key,
      httpClient: httpClient,
      clock: clock,
      scheduler: scheduler,
    );
    SessionNotOpened refuse(String message, {bool keyRefused = false}) {
      client.close();
      return SessionNotOpened(message, keyRefused: keyRefused);
    }

    final found = await client.discover();
    if (found is ApiSignedOut<AiredAbilities>) {
      return refuse(BoardWords.keyRefused, keyRefused: true);
    }
    if (found is! ApiOk<AiredAbilities>) {
      return refuse(
        found is ApiNotSent<AiredAbilities>
            ? found.message
            : Words.cannotReachAired(address.text),
      );
    }
    final abilities = found.value;

    String? station;
    String? stationName;
    final me = abilities.me;
    if (me != null && me.stations.isNotEmpty) {
      station = me.stations.first.id;
      stationName = me.stations.first.name;
    } else {
      final list = await client.stations();
      if (list is ApiSignedOut<List<String>>) {
        return refuse(BoardWords.keyRefused, keyRefused: true);
      }
      if (list is! ApiOk<List<String>>) return refuse(Words.cannotReachAired(address.text));
      if (list.value.isNotEmpty) station = list.value.first;
    }
    if (station == null) return refuse(BoardWords.noStation);

    final session = StationSession.forStation(
      address: address,
      client: client,
      key: key,
      station: station,
      stationName: stationName,
      abilities: abilities,
      clock: clock,
      scheduler: scheduler,
      openSocket: openSocket,
      wallClock: wallClock,
      onStationPc: onStationPc,
    );
    session.connection.start();
    return SessionOpened(session);
  }

  /// The session for a station already known (what [open] makes once it has asked Aired;
  /// tests make one directly). The live status is not started: call `connection.start()`.
  factory StationSession.forStation({
    required AiredAddress address,
    required AiredApiClient client,
    required KeySource key,
    required String station,
    required AiredAbilities abilities,
    required MonotonicClock clock,
    required Scheduler scheduler,
    String? stationName,
    LiveSocketOpener openSocket = openLiveSocket,
    WallClock? wallClock,
    bool onStationPc = false,
  }) {
    late final StationSession session;
    final connection = LiveConnection(
      station: station,
      address: address,
      key: key,
      open: openSocket,
      probe: client.stations,
      clock: clock,
      scheduler: scheduler,
      wallClock: wallClock,
      client: client,
      onStationPc: onStationPc,
      onRediscover: () => unawaited(session._rediscover()),
    );
    final sender = CommandSender(
      client: client,
      station: station,
      freshness: () => connection.freshness.level,
      labelSourceApp: () => session._abilities.mayLabelSourceApp,
      clock: clock,
      wallClock: wallClock,
    )..follow(connection);
    return session = StationSession._(
      address: address,
      client: client,
      connection: connection,
      sender: sender,
      clock: clock,
      scheduler: scheduler,
      station: station,
      onStationPc: onStationPc,
      abilities: abilities,
      stationName: stationName,
    );
  }

  final AiredAddress address;
  final AiredApiClient client;
  final LiveConnection connection;
  final CommandSender sender;
  final MonotonicClock clock;
  final Scheduler scheduler;

  /// The station's id.
  final String station;

  /// This is the station PC's own app (it reads Aired's key file itself).
  final bool onStationPc;

  AiredAbilities _abilities;
  final String? _stationName;
  final List<void Function()> _leftScreen = [];
  bool _closed = false;

  AiredAbilities get abilities => _abilities;

  /// This screen is on the station PC itself (its own app, or a browser there): the band
  /// may then point at the safe board (contract 8.5).
  bool get onThisPc =>
      onStationPc ||
      (_abilities.me?.thisPc ?? false) ||
      address.host == '127.0.0.1' ||
      address.host == 'localhost' || // not shown
      address.host == '::1';

  /// The station's name as people write it, else its id (contract 6.4).
  String get stationName => connection.lastStatus?.name ?? _stationName ?? station;

  /// This screen's name, for the fixed reason sent with a button (contract 9.5).
  String get screenName => _abilities.me?.name ?? BoardWords.thisScreen;

  StationStatus? get status => connection.lastStatus;

  /// Told when the person leaves the screen a press was made on.
  void addLeftScreenListener(void Function() listener) => _leftScreen.add(listener);
  void removeLeftScreenListener(void Function() listener) => _leftScreen.remove(listener);

  /// The person went to another screen (or came back from one): every unsent press, every
  /// offer and every Try again made before it is dead (the sender's rule), and any question
  /// left open is closed.
  void navigatedAway() {
    sender.interrupted(Interruption.navigatedAway);
    for (final l in List.of(_leftScreen)) {
      l();
    }
  }

  /// The app is no longer in front: not live at once.
  void suspended() {
    if (!_closed) connection.suspended();
  }

  /// The app is in front again: not live until a fresh status arrives.
  void resumed() {
    if (!_closed) connection.resumed();
  }

  Future<void> _rediscover() async {
    final found = await client.discover();
    if (found is ApiOk<AiredAbilities> && !_closed) _abilities = found.value;
  }

  Future<void> close() async {
    if (_closed) return;
    _closed = true;
    _leftScreen.clear();
    await connection.dispose();
    client.close();
  }
}
