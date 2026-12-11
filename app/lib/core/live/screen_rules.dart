import '../../words/words.dart';
import 'freshness.dart';

/// What a screen does at each level of staleness (design 11.4; contract 8.2). Screens read
/// this; none works it out for itself.
class DisplayRules {
  const DisplayRules._({
    required this.mark,
    required this.amberBand,
    required this.greyed,
    required this.showAsOf,
    required this.metersSaySlow,
    required this.movingThingsRemoved,
    required this.countdownsRun,
    required this.showReason,
    required this.offerTryNow,
    required this.fullScreenSignedOut,
    required this.bandSentence,
  });

  factory DisplayRules.of(Freshness level) => switch (level) {
        Freshness.live => const DisplayRules._(
            mark: Words.markLive,
            amberBand: false,
            greyed: false,
            showAsOf: false,
            metersSaySlow: false,
            movingThingsRemoved: false,
            countdownsRun: true,
            showReason: false,
            offerTryNow: false,
            fullScreenSignedOut: false,
            bandSentence: null,
          ),
        Freshness.slow => const DisplayRules._(
            mark: Words.markSlow,
            amberBand: false,
            greyed: false,
            showAsOf: false,
            metersSaySlow: true,
            movingThingsRemoved: false,
            countdownsRun: true,
            showReason: false,
            offerTryNow: false,
            fullScreenSignedOut: false,
            bandSentence: null,
          ),
        Freshness.notLive => const DisplayRules._(
            mark: Words.markNotLive,
            amberBand: true,
            greyed: true,
            showAsOf: true,
            metersSaySlow: false,
            movingThingsRemoved: false,
            countdownsRun: false,
            showReason: false,
            offerTryNow: false,
            fullScreenSignedOut: false,
            bandSentence: Words.losingThisScreen,
          ),
        Freshness.longGone => const DisplayRules._(
            mark: Words.markNotLive,
            amberBand: true,
            greyed: true,
            showAsOf: true,
            metersSaySlow: false,
            movingThingsRemoved: true,
            countdownsRun: false,
            showReason: true,
            offerTryNow: true,
            fullScreenSignedOut: false,
            bandSentence: Words.losingThisScreen,
          ),
        Freshness.starting => const DisplayRules._(
            mark: Words.markNotLive,
            amberBand: true,
            greyed: true,
            showAsOf: false,
            metersSaySlow: false,
            movingThingsRemoved: false,
            countdownsRun: false,
            showReason: false,
            offerTryNow: false,
            fullScreenSignedOut: false,
            bandSentence: Words.starting,
          ),
        Freshness.signedOut => const DisplayRules._(
            mark: Words.markNotLive,
            amberBand: false,
            greyed: true,
            showAsOf: false,
            metersSaySlow: false,
            movingThingsRemoved: true,
            countdownsRun: false,
            showReason: false,
            offerTryNow: false,
            fullScreenSignedOut: true,
            bandSentence: null,
          ),
      };

  /// `● LIVE`, `◐ SLOW` or `○ NOT LIVE`.
  final String mark;
  final bool amberBand;

  /// Everything greyed (still readable).
  final bool greyed;

  /// Headed "as of <time>" (the time of the picture: `FreshnessReading.asOf`).
  final bool showAsOf;

  /// Meters hold their last value and say "(slow)".
  final bool metersSaySlow;

  /// Progress bars, countdowns and meters are removed, not frozen (a frozen countdown looks
  /// alive).
  final bool movingThingsRemoved;

  /// Countdowns run; when false they stop and show the time they were last right.
  final bool countdownsRun;

  /// The band names the reason (`reasonSentence`).
  final bool showReason;
  final bool offerTryNow;

  /// "This screen is no longer paired with (station)." with **Pair again**; no controls.
  final bool fullScreenSignedOut;

  /// The band's first sentence. The amber band always carries "Losing this screen does not
  /// stop the station." ([Words.losingThisScreen]).
  final String? bandSentence;
}

/// The Long gone band's reason in words (contract 8.5).
String reasonSentence(
  NotLiveReason reason, {
  required String address,
  String relaySince = '',
}) =>
    switch (reason) {
      NotLiveReason.noNetwork => Words.reasonNoNetwork,
      NotLiveReason.cannotReach => Words.reasonCannotReach(address),
      NotLiveReason.relayNotConnected => Words.reasonRelayNotConnected(relaySince),
      NotLiveReason.notSending => Words.reasonNotSending,
    };

/// Every control whose state depends on how fresh the picture is (design 9.2; contract
/// 8.4). Controls of things not built now (Start next, hot buttons and carts, Wait/Go:
/// contract 17) are not listed; when built they join [ControlKind.actsOnPicture].
enum AiredControl {
  skip(ControlKind.actsOnPicture),
  playNow(ControlKind.actsOnPicture),
  publish(ControlKind.actsOnPicture),
  reload(ControlKind.actsOnPicture),

  /// LIVE: putting a live source on air (`live_on`).
  liveOn(ControlKind.actsOnPicture),

  /// LIVE: Start break (`start_break`), on the board or on a phone.
  startBreak(ControlKind.actsOnPicture),

  /// LIVE: allowing a phone.
  allowPhone(ControlKind.actsOnPicture),

  /// Allow, for an assistant's request.
  allowAssistant(ControlKind.actsOnPicture),

  /// Stop: makes silence, but always stays on (an emergency stop must never be hidden).
  stop(ControlKind.makesSafe),

  /// Back to log (`resume`).
  backToLog(ControlKind.makesSafe),

  /// Let Aired take over (design 9.2): returns the station to its log.
  letAiredTakeOver(ControlKind.makesSafe),

  /// LIVE: End remote (`live_off`) on the board; Back to the station on a phone.
  endRemote(ControlKind.makesSafe),

  /// No, for an assistant's request.
  declineAssistant(ControlKind.declines),

  /// Phone: Mute. It acts on the phone itself, with no network needed.
  phoneMute(ControlKind.onThisDevice);

  const AiredControl(this.kind);
  final ControlKind kind;
}

enum ControlKind {
  /// Acts on what the screen shows: off while the screen is not live.
  actsOnPicture,

  /// Makes the station safe: stays on, and says the display is not live.
  makesSafe,

  /// Refuses something: changes nothing on air, stays on.
  declines,

  /// Acts on this device only: always on.
  onThisDevice,
}

/// Whether a control is on, and the line shown with it.
class ControlState {
  const ControlState({required this.enabled, this.line});
  final bool enabled;

  /// Off: why ("Not connected: these are off until the live display is back."). On while
  /// not live: the added warning, naming what this control asks for ("The display is not
  /// live. Aired will still be asked to stop the station."). Null otherwise.
  final String? line;
}

/// The one rule (design 9.2; contract 8.4): "A control that acts on what the screen shows is
/// off while the screen is not live. A control that makes the station safe stays on, and
/// says the display is not live."
ControlState controlState(AiredControl control, Freshness level) {
  if (level == Freshness.signedOut) {
    // Signed out: no controls at all, except what acts on the phone itself.
    return ControlState(enabled: control.kind == ControlKind.onThisDevice);
  }
  if (level.isLive) return const ControlState(enabled: true);
  return switch (control.kind) {
    ControlKind.actsOnPicture =>
      const ControlState(enabled: false, line: Words.controlsOffNotLive),
    // Each says what Aired will still be asked to do: its own line, never another's
    // (review APP-A3 I1: Back to log must not say "stop the station").
    ControlKind.makesSafe => ControlState(
        enabled: true,
        line: switch (control) {
          AiredControl.backToLog || AiredControl.letAiredTakeOver => Words.backToLogNotLive,
          AiredControl.endRemote => Words.endRemoteNotLive,
          _ => Words.safeControlNotLive,
        },
      ),
    ControlKind.declines => const ControlState(enabled: true),
    ControlKind.onThisDevice => const ControlState(enabled: true),
  };
}
