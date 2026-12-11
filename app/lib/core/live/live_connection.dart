import 'dart:async';
import 'dart:convert';

import '../api/address.dart';
import '../api/api_client.dart';
import '../api/api_result.dart';
import '../json/json_fields.dart';
import '../models/status.dart';
import '../time/clock.dart';
import 'freshness.dart';
import 'live_socket.dart';

/// Asks Aired something cheap after the live status could not be opened, to tell a key that
/// is no longer good (401: signed out) from a PC that cannot be reached.
typedef ReachProbe = Future<ApiResult<Object?>> Function();

/// The live status of one station for one screen (contract 7, 8.3): ONE connection per
/// station per screen, shared by everything on it; reconnects by itself after 1 s, then more
/// slowly, up to every 10 s, for as long as it is running; **Try now** tries at once.
///
/// It owns the station's [FreshnessTracker], so the staleness state is decided here and
/// nowhere else. It never sends a command and never polls.
class LiveConnection {
  LiveConnection({
    required this.station,
    required this.address,
    required this._key,
    required this._open,
    required this._probe,
    required MonotonicClock clock,
    required this._scheduler,
    this.shortForm = false,
  })  : _clock = clock,
        tracker = FreshnessTracker(createdAt: clock.elapsed);

  /// The waits between tries: 1 s, then more slowly, up to every 10 s (contract 8.3).
  static const List<Duration> backoff = [
    Duration(seconds: 1),
    Duration(seconds: 2),
    Duration(seconds: 4),
    Duration(seconds: 8),
    Duration(seconds: 10),
  ];

  final String station;
  final AiredAddress address;

  /// Ask for one short message a second (contract 7.1). Only when the Aired lists
  /// `events_short`: an older one refuses the parameters (400).
  final bool shortForm;

  final KeySource _key;
  final LiveSocketOpener _open;
  final ReachProbe _probe;
  final MonotonicClock _clock;
  final Scheduler _scheduler;

  /// The one staleness state for this station on this screen.
  final FreshnessTracker tracker;

  final StreamController<StationStatus> _statuses = StreamController.broadcast();
  final StreamController<void> _changes = StreamController.broadcast();

  LiveSocket? _socket;
  // Cancelled in _drop.
  // ignore: cancel_subscriptions
  StreamSubscription<String>? _subscription;
  CancelScheduled? _retry;
  int _failures = 0;
  bool _running = false;
  bool _connecting = false;
  int _generation = 0;

  /// The last message that could not be read, for a report.
  String? lastProblem;

  /// Every status as it arrives (starting messages included).
  Stream<StationStatus> get statuses => _statuses.stream;

  /// Something changed: a message, a connection opened or closed, signed out. A screen also
  /// reads [freshness] on its own tick, because age grows with no event at all.
  Stream<void> get changes => _changes.stream;

  FreshnessReading get freshness => tracker.read(_clock.elapsed);

  StationStatus? get lastStatus => tracker.lastStatus;

  bool get running => _running;

  /// When the next try is due, for tests and a "trying again in…" line; null when none.
  Duration? get nextTryIn => _nextTryIn;
  Duration? _nextTryIn;

  Uri get _uri => address.ws(
        '/api/v1/stations/$station/events',
        shortForm ? 'rate=1&short=1' : null,
      );

  /// Starts connecting, and keeps the connection up until [stop].
  void start() {
    if (_running) return;
    _running = true;
    unawaited(_connect());
  }

  /// **Try now**: tries at once, and starts the backoff again from 1 s.
  void tryNow() {
    if (!_running || _socket != null || _connecting) return;
    _cancelRetry();
    _failures = 0;
    unawaited(_connect());
  }

  /// After pairing again: start afresh.
  void pairedAgain() {
    tracker.pairedAgain();
    _failures = 0;
    if (_running && _socket == null && !_connecting) {
      _cancelRetry();
      unawaited(_connect());
    }
  }

  /// Closes the connection and stops trying.
  Future<void> stop() async {
    _running = false;
    _generation++;
    _cancelRetry();
    await _drop();
  }

  Future<void> dispose() async {
    await stop();
    await _statuses.close();
    await _changes.close();
  }

  Future<void> _connect() async {
    if (!_running || _connecting) return;
    _connecting = true;
    final generation = ++_generation;
    LiveSocket? socket;
    try {
      final key = await _key();
      socket = await _open(_uri, key);
    } on Object {
      socket = null;
    }
    _connecting = false;
    if (generation != _generation || !_running) {
      if (socket != null) unawaited(socket.close());
      return;
    }
    if (socket == null) {
      await _failedToOpen();
      return;
    }
    _socket = socket;
    tracker.opened(_clock.elapsed);
    _changed();
    _subscription = socket.messages.listen(
      _onMessage,
      onError: (Object _) => _onClosed(generation),
      onDone: () => _onClosed(generation),
      cancelOnError: true,
    );
  }

  void _onMessage(String text) {
    final StationStatus status;
    try {
      status = StationStatus.fromJson(jsonDecode(text), 'live status');
    } on ModelError catch (e) {
      // Not used: the picture simply ages, which is the safe direction.
      lastProblem = e.message;
      return;
    } on FormatException catch (e) {
      lastProblem = 'not JSON: ${e.message}';
      return;
    }
    if (status.station != station) {
      lastProblem = 'a message for station ${status.station}';
      return;
    }
    _failures = 0;
    tracker.message(status, _clock.elapsed);
    _statuses.add(status);
    _changed();
  }

  void _onClosed(int generation) {
    if (generation != _generation) return;
    unawaited(_drop());
    tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
    _changed();
    _scheduleRetry();
  }

  Future<void> _failedToOpen() async {
    // Why? A key that is no longer good is answered 401 on any route.
    final answer = await _probe();
    if (!_running) return;
    switch (answer) {
      case ApiSignedOut():
        tracker
          ..disconnected(_clock.elapsed, NotLiveReason.cannotReach)
          ..signedOut();
        _changed();
        return; // No more tries until paired again.
      case ApiNoAnswer():
      case ApiNotSent():
        tracker.disconnected(_clock.elapsed, NotLiveReason.cannotReach);
      default:
        tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
    }
    _changed();
    _scheduleRetry();
  }

  void _scheduleRetry() {
    if (!_running) return;
    _cancelRetry();
    final wait = backoff[_failures < backoff.length ? _failures : backoff.length - 1];
    _failures++;
    _nextTryIn = wait;
    _retry = _scheduler.after(wait, () {
      _retry = null;
      _nextTryIn = null;
      unawaited(_connect());
    });
  }

  void _cancelRetry() {
    _retry?.call();
    _retry = null;
    _nextTryIn = null;
  }

  Future<void> _drop() async {
    final sub = _subscription;
    final socket = _socket;
    _subscription = null;
    _socket = null;
    await sub?.cancel();
    await socket?.close();
  }

  void _changed() {
    if (!_changes.isClosed) _changes.add(null);
  }
}
