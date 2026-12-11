import '../models/status.dart';
import '../time/station_time.dart';

/// How fresh a screen's picture of one station is: the ONE staleness state of the app
/// (contract section 8; design 11.4). Every screen obeys it; nothing else decides.
enum Freshness {
  /// Age under 1.5 s. `● LIVE`. Everything on.
  live,

  /// Age 1.5 s to 3 s. `◐ SLOW`. Still live; controls on; meters hold and say "(slow)".
  slow,

  /// Age over 3 s, no connection, or the last message was over 3 s old when sent.
  /// `○ NOT LIVE` and an amber band.
  notLive,

  /// Not live for over 60 s: moving things are removed, and the band says why.
  longGone,

  /// Connected, and Aired has no status yet. Controls as [notLive].
  starting,

  /// A request was answered 401: the key is not known. Full screen; no controls.
  signedOut;

  /// Live or slow: the picture may be acted on.
  bool get isLive => this == live || this == slow;
}

/// Why a screen is not live, for the Long gone band (contract 8.5), in that order of
/// precedence.
enum NotLiveReason {
  /// "This device has no network".
  noNetwork,

  /// "Can't reach the station PC at <address>": no connection could be made.
  cannotReach,

  /// "The station PC is not connected to aired.com (since …)": through the relay only.
  relayNotConnected,

  /// "Aired is not sending live status": connected, but the messages are old or stopped.
  notSending,
}

/// One reading of the staleness state at a moment.
class FreshnessReading {
  const FreshnessReading({
    required this.level,
    this.ageMs,
    this.asOf,
    this.notLiveFor,
    this.reason,
  });

  final Freshness level;

  /// The picture's age: time since the last status arrived plus its `age_ms`. Null when
  /// there has been no status.
  final int? ageMs;

  /// When the picture on screen was made, for "as of <time>". Null when there is none.
  final StationTime? asOf;

  /// How long the screen has not been live; null while it is.
  final Duration? notLiveFor;

  /// Why, when not live and the reason is known.
  final NotLiveReason? reason;
}

/// The staleness state machine (contract 8.1 to 8.3; design 11.4).
///
/// It is fed events (connected, a message arrived, disconnected, signed out) stamped with
/// the device's steady clock, and [read] works out the level for any moment. It never looks
/// at the device's wall clock or compares it with `time` in the status, so a device with the
/// wrong time cannot fool it. It holds no timers: a screen reads it on its own tick.
class FreshnessTracker {
  FreshnessTracker({required this._createdAt});

  /// Under this, Live; from it to [notLiveAfterMs], Slow.
  static const int slowFromMs = 1500;

  /// Over this, Not live (the same line Aired and the built-in page draw).
  static const int notLiveAfterMs = 3000;

  /// Not live for over this: Long gone.
  static const Duration longGoneAfter = Duration(seconds: 60);

  final Duration _createdAt;
  bool _connected = false;
  Duration? _connectedAt;
  bool _signedOut = false;
  NotLiveReason _reason = NotLiveReason.cannotReach;

  /// The last message of any kind, and when it arrived.
  Duration? _lastArrival;
  bool _lastWasStarting = false;

  /// The last status with a time (not a starting message), when it arrived, its `age_ms`.
  StationStatus? _lastGood;
  Duration? _lastGoodArrival;
  int _lastGoodAgeMs = 0;

  /// The latest moment the display was known to be live; it is not live after it.
  Duration? _liveUntil;

  /// The app was suspended (or the clocks jumped): not live until a status arrives after it
  /// (review I2). The steady clock may not count time asleep, so a picture from before can
  /// look young when it is not.
  bool _awaitingFresh = false;

  /// The last status with a time, for drawing the greyed picture.
  StationStatus? get lastStatus => _lastGood;

  bool get connected => _connected;

  /// The live status connection opened.
  void opened(Duration at) {
    _connected = true;
    _connectedAt = at;
    _lastWasStarting = false;
    _lastArrival = null;
  }

  /// The connection ended or could not be made, and why.
  void disconnected(Duration at, NotLiveReason reason) {
    _reason = reason;
    if (_connected) {
      final until = _liveUntil;
      if (until != null && until > at) _liveUntil = at;
    }
    _connected = false;
  }

  /// Whether the device has a network at all, when the platform can tell. Without one the
  /// reason is always "This device has no network" (it comes first in contract 8.5).
  bool deviceHasNetwork = true;

  /// A reason learnt another way (through the relay: the station PC is not connected).
  void setReason(NotLiveReason reason) => _reason = reason;

  /// A live status message arrived (or a status was read).
  void message(StationStatus status, Duration at) {
    _lastArrival = at;
    if (status.isStarting) {
      _lastWasStarting = true;
      return;
    }
    _lastWasStarting = false;
    _awaitingFresh = false;
    final age = status.ageMs ?? 0;
    _lastGood = status;
    _lastGoodArrival = at;
    _lastGoodAgeMs = age;
    // A negative age is impossible (contract 6: "never negative"); the model refuses it, and
    // this keeps a stray one from stretching the live window (review I5).
    if (age >= 0 && age <= notLiveAfterMs) {
      final until = at + Duration(milliseconds: notLiveAfterMs - age);
      final current = _liveUntil;
      if (current == null || until > current) _liveUntil = until;
    } else {
      // Aired says this one was already old: the display is not live from now at the latest.
      final current = _liveUntil;
      if (current != null && current >= at) {
        _liveUntil = at - const Duration(microseconds: 1);
      }
      _reason = NotLiveReason.notSending;
    }
  }

  /// The app was suspended or resumed, or the device's wall clock jumped against its steady
  /// clock (a sign of sleeping): the picture on screen is of unknown age. Not live at once,
  /// and until a status arrives after this.
  void suspended(Duration at) {
    _awaitingFresh = true;
    final current = _liveUntil;
    if (current != null && current >= at) {
      _liveUntil = at - const Duration(microseconds: 1);
    }
  }

  /// Any answer was 401.
  void signedOut() => _signedOut = true;

  /// The screen was paired again: start afresh.
  void pairedAgain() => _signedOut = false;

  FreshnessReading read(Duration now) {
    final good = _lastGood;
    final goodArrival = _lastGoodArrival;
    final ageMs = goodArrival == null ? null : (now - goodArrival).inMilliseconds + _lastGoodAgeMs;
    final asOf = good?.time;

    if (_signedOut) {
      return FreshnessReading(level: Freshness.signedOut, ageMs: ageMs, asOf: asOf);
    }

    if (_connected) {
      const grace = Duration(milliseconds: notLiveAfterMs);
      final last = _lastArrival;
      if (_lastWasStarting) {
        // Aired says it has no status yet.
        if (now - last! <= grace) {
          return FreshnessReading(level: Freshness.starting, ageMs: ageMs, asOf: asOf);
        }
      } else if (last == null) {
        // Just connected, nothing heard yet. Only a screen that has never had a status says
        // "starting"; one that had a picture stays not live until a status comes.
        if (good == null && now - _connectedAt! <= grace) {
          return FreshnessReading(level: Freshness.starting, ageMs: ageMs, asOf: asOf);
        }
      } else if (!_awaitingFresh) {
        final until = _liveUntil;
        if (until != null && now <= until) {
          return FreshnessReading(
            level: ageMs! < slowFromMs ? Freshness.live : Freshness.slow,
            ageMs: ageMs,
            asOf: asOf,
          );
        }
      }
    }

    final since = _notLiveSince(now);
    final notLiveFor = now - since;
    final reason = !deviceHasNetwork
        ? NotLiveReason.noNetwork
        : (_connected ? NotLiveReason.notSending : _reason);
    return FreshnessReading(
      level: notLiveFor > longGoneAfter ? Freshness.longGone : Freshness.notLive,
      ageMs: ageMs,
      asOf: asOf,
      notLiveFor: notLiveFor,
      reason: reason,
    );
  }

  /// The moment the display stopped being live: the end of the last live stretch, or,
  /// for a screen never live, when it opened.
  Duration _notLiveSince(Duration now) {
    final until = _liveUntil;
    if (until == null) return _createdAt;
    return until > now ? now : until;
  }
}
