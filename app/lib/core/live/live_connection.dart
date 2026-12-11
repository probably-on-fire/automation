import 'dart:async';
import 'dart:convert';

import '../api/address.dart';
import '../api/api_client.dart';
import '../api/api_result.dart';
import '../json/json_fields.dart';
import '../models/status.dart';
import '../time/clock.dart';
import 'freshness.dart';
import 'interruption.dart';
import 'live_socket.dart';

/// Asks Aired something cheap after the live status could not be opened, to tell a key that
/// is no longer good (401: signed out) from a PC that cannot be reached.
typedef ReachProbe = Future<ApiResult<Object?>> Function();

/// Reads the device's wall clock. Only ever compared with the steady clock, to notice the
/// device sleeping; never used for any age.
typedef WallClock = DateTime Function();

/// The live status of one station for one screen (contract 7, 8.3): ONE connection per
/// station per screen, shared by everything on it; reconnects by itself after 1 s, then more
/// slowly, up to every 10 s, for as long as it is running; **Try now** tries at once.
///
/// It owns the station's [FreshnessTracker], so the staleness state is decided here and
/// nowhere else. It never sends a command and never polls.
///
/// Fix round 1:
/// - a connection that is open but silent for [silenceLimit] is closed and opened again
///   (review I3), and **Try now** works on such a connection;
/// - the app being suspended or resumed ([suspended], [resumed]), or the wall clock jumping
///   against the steady clock, makes the screen not live at once until a fresh status arrives
///   (review I2);
/// - at most one connection at a time, whatever the order of tries, probes and Try now
///   (review I4);
/// - a 401 on any request through [client] signs the screen out (review I7).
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
    WallClock? wallClock,
    this.client,
    this.silenceLimit = const Duration(seconds: 5),
    this.onRediscover,
    this.onStationPc = false,
  })  : _clock = clock,
        _wall = wallClock ?? DateTime.now,
        tracker = FreshnessTracker(createdAt: clock.elapsed) {
    client?.addSignedOutListener(signedOut);
  }

  /// The waits between tries: 1 s, then more slowly, up to every 10 s (contract 8.3).
  static const List<Duration> backoff = [
    Duration(seconds: 1),
    Duration(seconds: 2),
    Duration(seconds: 4),
    Duration(seconds: 8),
    Duration(seconds: 10),
  ];

  /// How often the connection checks for silence and for the clocks jumping.
  static const Duration tickEvery = Duration(seconds: 1);

  /// A difference this large between how far the wall clock and the steady clock moved in
  /// one tick means the device slept (or its clock was set): treat it as a suspend.
  static const Duration clockJumpLimit = Duration(seconds: 2);

  final String station;
  final AiredAddress address;

  /// Ask for one short message a second (contract 7.1). Only when the Aired lists
  /// `events_short`: an older one refuses the parameters (400).
  final bool shortForm;

  /// The station's API client: a 401 on any of its requests signs this screen out.
  final AiredApiClient? client;

  /// Aired sends at least one message a second (contract 7.1). Nothing at all for this long
  /// on an open connection: it is dead though it looks open, so it is closed and reopened.
  final Duration silenceLimit;

  /// Asked to run contract section 4's steps again (the probe answered 404: the station may
  /// have been removed or Aired replaced; contract 8.3, review M9).
  final void Function()? onRediscover;

  /// This is the station PC's own app, which reads Aired's key file (contract 3.2). There,
  /// a 401 first re-reads the key and asks once more; only a second refusal signs out
  /// (contract 8.2; review N8).
  final bool onStationPc;

  final List<void Function(Interruption)> _interruptionListeners = [];

  /// Told on a suspend, a resume, a clock jump, and the screen going live or not live, so
  /// the command sender can kill Try agains (fix round 2, N1, N2).
  void addInterruptionListener(void Function(Interruption) listener) =>
      _interruptionListeners.add(listener);

  void removeInterruptionListener(void Function(Interruption) listener) =>
      _interruptionListeners.remove(listener);

  void _interrupt(Interruption kind) {
    for (final l in List.of(_interruptionListeners)) {
      l(kind);
    }
  }

  /// Whether the screen was live when last looked at, to notice it changing.
  bool _wasLive = false;

  void _noteLevel() {
    final live = tracker.read(_clock.elapsed).level.isLive;
    if (live != _wasLive) {
      _wasLive = live;
      _interrupt(Interruption.stalenessChanged);
    }
  }

  /// A probe is out: its own answer decides about signing out.
  bool _probing = false;
  bool _confirmingSignOut = false;

  final KeySource _key;
  final LiveSocketOpener _open;
  final ReachProbe _probe;
  final MonotonicClock _clock;
  final WallClock _wall;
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
  CancelScheduled? _ticker;
  int _failures = 0;
  bool _running = false;
  bool _suspended = false;
  bool _connecting = false;
  int _generation = 0;

  /// When anything was last heard on the open connection (or when it opened).
  Duration? _lastHeard;

  /// The two clocks at the last tick, to notice a jump between them.
  DateTime? _lastWall;
  Duration? _lastSteady;

  /// The last message that could not be read, for a report.
  String? lastProblem;

  /// Every status as it arrives (starting messages included).
  Stream<StationStatus> get statuses => _statuses.stream;

  /// Something changed: a message, a connection opened or closed, signed out. A screen also
  /// reads [freshness] on its own tick, because age grows with no event at all.
  Stream<void> get changes => _changes.stream;

  /// The staleness reading now. Checks the clocks first, so a screen woken from sleep never
  /// shows its old picture as live, even before the next tick.
  FreshnessReading get freshness {
    _checkClocks();
    _noteLevel();
    return tracker.read(_clock.elapsed);
  }

  StationStatus? get lastStatus => tracker.lastStatus;

  bool get running => _running;

  /// Whether a connection is open now (it may still be silent).
  bool get connected => _socket != null;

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
    _ticker ??= _scheduler.every(tickEvery, _tick);
    _markClocks();
    unawaited(_connect());
  }

  /// **Try now**: tries at once, and starts the backoff again from 1 s. On a connection that
  /// is open but not live (silent, or sending old pictures), closes it and opens a new one.
  void tryNow() {
    if (!_running || _suspended || _connecting) return;
    if (_socket != null) {
      if (tracker.read(_clock.elapsed).level.isLive) return;
      _reopen(NotLiveReason.notSending, now: true);
      return;
    }
    _cancelRetry();
    _failures = 0;
    unawaited(_connect());
  }

  /// After pairing again: start afresh.
  void pairedAgain() {
    tracker.pairedAgain();
    _failures = 0;
    if (_running && !_suspended && _socket == null && !_connecting) {
      _cancelRetry();
      unawaited(_connect());
    }
  }

  /// A 401 from any request: signed out. The connection is closed and nothing is tried
  /// until [pairedAgain].
  void signedOut() {
    if (tracker.read(_clock.elapsed).level == Freshness.signedOut) return;
    if (_probing) return; // the probe's own answer decides
    if (onStationPc) {
      unawaited(_confirmSignedOut());
      return;
    }
    _latchSignedOut();
  }

  /// On the station PC: ask once more, with the key read afresh (the probe reads it again
  /// through the client), before signing out.
  Future<void> _confirmSignedOut() async {
    if (_confirmingSignOut) return;
    _confirmingSignOut = true;
    ApiResult<Object?> answer;
    _probing = true;
    try {
      answer = await _probe();
    } on Object {
      answer = const ApiNotSent('');
    } finally {
      _probing = false;
      _confirmingSignOut = false;
    }
    if (answer is ApiSignedOut<Object?>) {
      _latchSignedOut();
    } else if (_running && !_suspended && _socket != null) {
      // The live connection may still carry the old key: open it again with the new one.
      _reopen(NotLiveReason.notSending, now: true);
    }
  }

  void _latchSignedOut() {
    if (tracker.read(_clock.elapsed).level == Freshness.signedOut) return;
    _generation++;
    _cancelRetry();
    _connecting = false;
    unawaited(_drop());
    tracker
      ..disconnected(_clock.elapsed, NotLiveReason.cannotReach)
      ..signedOut();
    _changed();
  }

  /// The app went to the background (or the screen is about to sleep): not live at once,
  /// the connection closed, nothing tried until [resumed].
  void suspended() {
    _suspended = true;
    tracker.suspended(_clock.elapsed);
    _interrupt(Interruption.suspended);
    _generation++;
    _cancelRetry();
    _connecting = false;
    if (_socket != null) {
      unawaited(_drop());
      tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
    }
    _changed();
  }

  /// The app is in front again: still not live until a fresh status arrives; a new
  /// connection is opened at once.
  void resumed() {
    _suspended = false;
    tracker.suspended(_clock.elapsed);
    _interrupt(Interruption.suspended);
    _markClocks();
    _changed();
    if (!_running) return;
    _generation++;
    _cancelRetry();
    _connecting = false;
    _failures = 0;
    if (_socket != null) {
      unawaited(_drop());
      tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
    }
    unawaited(_connect());
  }

  /// Closes the connection and stops trying.
  Future<void> stop() async {
    _running = false;
    _generation++;
    _connecting = false;
    _cancelRetry();
    _ticker?.call();
    _ticker = null;
    await _drop();
  }

  Future<void> dispose() async {
    client?.removeSignedOutListener(signedOut);
    await stop();
    await _statuses.close();
    await _changes.close();
  }

  Future<void> _connect() async {
    if (!_running || _suspended || _connecting || _socket != null) return;
    if (tracker.read(_clock.elapsed).level == Freshness.signedOut) return;
    _connecting = true;
    final generation = ++_generation;
    LiveSocket? socket;
    try {
      final key = await _key();
      socket = await _open(_uri, key);
    } on Object {
      socket = null;
    }
    if (generation != _generation || !_running || _socket != null) {
      // Overtaken (Try now, a resume, stop, signed out): this one is not used.
      if (socket != null) unawaited(socket.close());
      return;
    }
    _connecting = false;
    if (socket == null) {
      await _failedToOpen(generation);
      return;
    }
    _socket = socket;
    _lastHeard = _clock.elapsed;
    tracker.opened(_clock.elapsed);
    _changed();
    _subscription = socket.messages.listen(
      (text) => _onMessage(generation, text),
      onError: (Object _) => _onClosed(generation),
      onDone: () => _onClosed(generation),
      cancelOnError: true,
    );
  }

  void _onMessage(int generation, String text) {
    if (generation != _generation) return;
    _checkClocks();
    if (generation != _generation) return; // the clocks jumped: this connection is gone
    _lastHeard = _clock.elapsed;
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
    } on Object {
      lastProblem = 'a message that could not be read';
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
    _generation++;
    unawaited(_drop());
    tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
    _changed();
    _scheduleRetry();
  }

  /// Closes the open connection and opens a new one: at once ([now]: Try now, a clock jump,
  /// a new key), or after the backoff (silence, which counts as a failure, review N6).
  void _reopen(NotLiveReason reason, {required bool now}) {
    _generation++;
    _cancelRetry();
    unawaited(_drop());
    tracker.disconnected(_clock.elapsed, reason);
    _changed();
    if (now) {
      _failures = 0;
      unawaited(_connect());
    } else {
      _scheduleRetry();
    }
  }

  Future<void> _failedToOpen(int generation) async {
    // Why? A key that is no longer good is answered 401 on any route.
    ApiResult<Object?> answer;
    _probing = true;
    try {
      answer = await _probe();
    } on Object {
      answer = const ApiNotSent('');
    } finally {
      _probing = false;
    }
    // Overtaken while asking (Try now, a resume, stop): the newer try decides.
    if (generation != _generation || !_running || _socket != null || _connecting) return;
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
      case ApiRefused(status: 404):
        tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
        onRediscover?.call();
      default:
        tracker.disconnected(_clock.elapsed, NotLiveReason.notSending);
    }
    _changed();
    _scheduleRetry();
  }

  void _tick() {
    if (!_running) return;
    _checkClocks();
    final heard = _lastHeard;
    if (_socket != null && heard != null && _clock.elapsed - heard >= silenceLimit) {
      _reopen(NotLiveReason.notSending, now: false);
    }
    _noteLevel();
  }

  void _markClocks() {
    _lastWall = _wall();
    _lastSteady = _clock.elapsed;
  }

  /// Notices the device having slept: the wall clock moved much further than the steady
  /// clock (or backwards against it). Then: not live at once, and a new connection.
  void _checkClocks() {
    final wall = _wall();
    final steady = _clock.elapsed;
    final lastWall = _lastWall;
    final lastSteady = _lastSteady;
    _lastWall = wall;
    _lastSteady = steady;
    if (lastWall == null || lastSteady == null) return;
    final drift = wall.difference(lastWall) - (steady - lastSteady);
    if (drift.abs() < clockJumpLimit) return;
    tracker.suspended(steady);
    _interrupt(Interruption.clockJump);
    _changed();
    if (_running && !_suspended && _socket != null) {
      _reopen(NotLiveReason.notSending, now: true);
    }
  }

  void _scheduleRetry() {
    if (!_running || _suspended) return;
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
    _lastHeard = null;
    await sub?.cancel();
    await socket?.close();
  }

  void _changed() {
    _noteLevel();
    if (!_changes.isClosed) _changes.add(null);
  }
}
