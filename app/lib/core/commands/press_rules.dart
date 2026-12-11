import '../../words/words.dart';
import '../live/freshness.dart';
import '../live/screen_rules.dart';
import '../models/status.dart';
import '../time/clock.dart';
import 'command_sender.dart';

/// When a button is armed again after a press (contract 10, rules 2 and 6; design 9.3).
///
/// - Off from the press until Aired answers, or 10 seconds pass.
/// - After a skip is accepted, off until the status shows a different item on air, or 2
///   seconds pass: two fast taps skip one item, not two.
class PressGuard {
  PressGuard(this._clock);

  static const Duration answerWait = Duration(seconds: 10);
  static const Duration skipSettles = Duration(seconds: 2);

  final MonotonicClock _clock;
  Duration? _pressedAt;
  Duration? _skippedAt;
  String? _skippedItemId;
  String? _skippedLogDate;

  /// The button was pressed and the command is being sent.
  void pressed() {
    _pressedAt = _clock.elapsed;
    _skippedAt = null;
  }

  /// Aired answered (or the sender gave up).
  void answered(PressResult r) {
    _pressedAt = null;
    // Done, or maybe done (no answer, a 500, an unreadable 200): a second tap must not skip
    // the next item (review M3).
    if (r.result.done != false && r.press.request.command == 'skip') {
      _skippedAt = _clock.elapsed;
      _skippedItemId = r.press.request.fields['item_id'] as String?;
      _skippedLogDate = r.press.request.fields['log_date'] as String?;
    }
  }

  /// Whether the button may be pressed now, given the status the screen shows.
  bool armed({StationStatus? status}) {
    final now = _clock.elapsed;
    final pressed = _pressedAt;
    if (pressed != null) {
      if (now - pressed < answerWait) return false;
      _pressedAt = null; // gave up waiting
    }
    final skipped = _skippedAt;
    if (skipped != null) {
      final onAir = status?.now;
      final sameItem = onAir != null &&
          onAir.itemId == _skippedItemId &&
          onAir.logDate == _skippedLogDate;
      if (sameItem && now - skipped < skipSettles) return false;
      _skippedAt = null;
    }
    return true;
  }
}

/// A question left open ("Skip "Blue Sky Morning"?") follows the display (design 9.2;
/// contract 8.4): if the screen stops being live while it is showing, it becomes "Not sent:
/// the display is not live." and nothing is sent, even if the display comes back.
class OpenQuestion {
  OpenQuestion(this.control);
  final AiredControl control;
  bool _void = false;

  /// Call whenever the staleness level may have changed, and just before acting on the
  /// answer.
  void follow(Freshness level) {
    if (!controlState(control, level).enabled) _void = true;
  }

  /// Whether a Yes may still send the command.
  bool get mayConfirm => !_void;

  /// The line that replaces the question once it is void.
  String? get line => _void ? Words.notSentNotLive : null;
}

/// A hold-to-confirm (design 9.1, 9.3; contract 10, rule 8): one pointer held inside the
/// button for the whole time. A second finger or a palm cancels; sliding off cancels; a key
/// held down never counts. The widget (track APP-A2) feeds it pointer events and ticks.
class HoldToConfirm {
  HoldToConfirm(this._clock, {this.hold = const Duration(seconds: 1)});

  final MonotonicClock _clock;
  final Duration hold;
  int? _pointer;
  Duration? _downAt;
  bool _spoiled = false;

  /// Every pointer down on the button now: a palm left down keeps the hold spoiled until it
  /// too is lifted (review M2).
  final Set<int> _down = {};

  bool get holding => _pointer != null && !_spoiled;

  /// How far through the hold, 0 to 1, for drawing.
  double get progress {
    final down = _downAt;
    if (!holding || down == null) return 0;
    final p = (_clock.elapsed - down).inMicroseconds / hold.inMicroseconds;
    return p.clamp(0.0, 1.0);
  }

  void pointerDown(int pointer) {
    _down.add(pointer);
    if (_down.length > 1 || _spoiled) {
      // A second finger or a palm: the whole hold is cancelled until every pointer is up.
      _spoiled = true;
      return;
    }
    _pointer = pointer;
    _downAt = _clock.elapsed;
  }

  /// The pointer moved; [inside] is whether it is still inside the button.
  void pointerMove(int pointer, {required bool inside}) {
    if (pointer == _pointer && !inside) _spoiled = true;
  }

  /// The pointer was lifted. True when this completes the hold (held inside the button for
  /// the full time with no other pointer).
  bool pointerUp(int pointer) {
    final done = pointer == _pointer && holding && _clock.elapsed - _downAt! >= hold;
    _lifted(pointer);
    return done;
  }

  /// The system took the pointer away (a system gesture, a scrolling parent, a call coming
  /// in). Never confirms (review M1).
  void pointerCancel(int pointer) {
    if (pointer == _pointer) _spoiled = true;
    _lifted(pointer);
  }

  /// A tick while held: true once, when the full time is reached with the pointer still
  /// down and inside. The command is sent then, without waiting for the finger to lift.
  bool tick() {
    if (!holding) return false;
    if (_clock.elapsed - _downAt! >= hold) {
      _spoiled = true; // fire once
      return true;
    }
    return false;
  }

  /// The app or window lost focus, or the button was switched off: the hold in progress is
  /// abandoned, and stays so until every pointer is up.
  void abandon() {
    if (_pointer != null || _down.isNotEmpty) _spoiled = true;
  }

  /// A key went down (or repeated). Keys never confirm a hold.
  bool key() => false;

  void _lifted(int pointer) {
    _down.remove(pointer);
    if (pointer == _pointer) {
      _pointer = null;
      _downAt = null;
    }
    // Spoiled stays until every pointer is up.
    if (_down.isEmpty) _spoiled = false;
  }
}
