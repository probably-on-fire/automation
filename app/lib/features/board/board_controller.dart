import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';

import '../../core/commands/command_request.dart';
import '../../core/commands/command_sender.dart';
import '../../core/commands/press_rules.dart';
import '../../core/core_words.dart';
import '../../core/live/freshness.dart';
import '../../core/live/interruption.dart';
import '../../core/live/screen_rules.dart';
import '../../core/models/status.dart';
import '../../words/words.dart';
import 'board_view.dart';
import 'board_words.dart';
import 'station_session.dart';

/// How the result line reads: done, not done, or not known.
enum ResultTone { good, problem, unknown }

/// The line under the controls that always says whether Aired answered (design 8.1), and
/// what may follow it.
class ResultLine {
  const ResultLine(
    this.message,
    this.tone, {
    this.last,
    this.checking = false,
    this.whileRepeatOffered,
  });

  /// The sentence, exactly: Aired's own, or the app core's.
  final String message;
  final ResultTone tone;

  /// The press this line is about, when something may follow it.
  final PressResult? last;

  /// Aired's record is being asked what happened.
  final bool checking;

  /// A sentence added only while the same request may still be sent again ("To send it
  /// again, use STOP again now."): once that is no longer true it is not shown.
  final String? whileRepeatOffered;
}

/// The one question the board asks before a control that changes what is on air
/// (design 9.1, Simple mode): `Skip "Blue Sky Morning"?` **Skip it** / **No**.
class BoardQuestion {
  BoardQuestion._(this.control, this.item, {this.repeat}) : _open = OpenQuestion(control);

  /// `AiredControl.skip` or `AiredControl.playNow`.
  final AiredControl control;

  /// The item it names: the one on screen when the button was pressed.
  final StatusItem item;

  /// Set when this asks to send an earlier press again with the same request id.
  final RepeatOffer? repeat;
  final OpenQuestion _open;

  /// Set once the question can no longer be answered Yes: the display stopped being live,
  /// or the item is no longer the one. The line replaces the question; nothing is sent.
  String? closedLine;

  String get text {
    final named = itemNamed(item, onAir: control == AiredControl.skip);
    if (control == AiredControl.skip) {
      return repeat == null ? BoardWords.skipQuestion(named) : BoardWords.skipAgainQuestion(named);
    }
    return repeat == null
        ? BoardWords.playNowQuestion(named)
        : BoardWords.playNowAgainQuestion(named);
  }

  String get yes {
    if (repeat != null) return BoardWords.sendAgain;
    return control == AiredControl.skip ? BoardWords.skipYes : BoardWords.playNowYes;
  }
}

/// What the board's controls do (design 8.1, 9, 10). Every command goes through the app
/// core's [CommandSender]: this decides only *when a person has confirmed*, and shows what
/// came back.
///
/// - **Skip this** and **Play now** ask one question naming the item. The press (and its
///   request id) is made at the moment of the Yes.
/// - **Stop** is confirmed by the hold; **Back to log** is one tap.
/// - A question left open follows the display: not live, or the item gone, and it becomes
///   a line saying nothing was sent. This does not wait for the screen to be drawn: the
///   controller hears the live connection's interruptions itself (the app hidden or shown,
///   the device's clock jumping, the display going live or not live) and closes the
///   question at once, so a question asked before the app was hidden can never be
///   answered Yes after it, however fast the connection comes back.
/// - After "busy" one tap on **Try again** sends again with no second question. That is
///   deliberate: the person confirmed seconds ago, the sender allows it once and only
///   within 10 s of the answer, and Aired still checks the item.
/// - After no answer: **Try again** first asks Aired's own record. If that shows the
///   request, its outcome is shown. Otherwise the same request may be sent once more, but
///   only after the control's own confirmation again (the question, the hold, the tap).
/// - After "busy": **Try again** sends once with a new id (the sender's rule).
/// - Nothing is ever sent later by itself.
class BoardController extends ChangeNotifier {
  BoardController(this.session) {
    for (final c in const [
      AiredControl.skip,
      AiredControl.playNow,
      AiredControl.stop,
      AiredControl.backToLog,
    ]) {
      _guards[c] = PressGuard(session.clock);
    }
    session.addLeftScreenListener(_leftScreen);
    session.connection.addInterruptionListener(_interrupted);
  }

  final StationSession session;
  final Map<AiredControl, PressGuard> _guards = {};

  /// A same-id repeat the sender offered for Stop or Back to log, waiting for that
  /// control's own confirmation.
  final Map<AiredControl, RepeatOffer> _repeats = {};
  bool _disposed = false;

  /// Counts the times the person left the board, so an answer that arrives after they
  /// left is not shown as an open question when they come back.
  int _left = 0;

  BoardQuestion? _question;
  bool _choosing = false;
  ResultLine? _result;

  BoardQuestion? get question => _question;

  /// The list of items for **Play now** is open.
  bool get choosingPlayNow => _choosing;
  ResultLine? get result => _result;

  /// The result line's words now.
  String? get resultText {
    final r = _result;
    if (r == null) return null;
    final extra = r.whileRepeatOffered;
    if (extra == null || r.last == null) return r.message;
    final control = r.last!.press.request.control;
    final offered =
        _repeats.containsKey(control) && _sender.tryAgainAllowed(r.last!) == TryAgain.sameId;
    return offered ? [r.message, extra].join(Words.space) : r.message;
  }

  CommandSender get _sender => session.sender;

  /// The command has been sent and Aired has not answered yet.
  bool waiting(AiredControl control) => _sender.waiting(control);

  /// Whether [control]'s button may be pressed now, by the re-arming rules (design 9.3):
  /// off until its answer, and Skip off until the status shows a different item or 2 s pass.
  bool armed(AiredControl control) =>
      !waiting(control) && _guards[control]!.armed(status: session.status);

  /// What may follow the result line now, by the sender's rules.
  TryAgain get tryAgainNow {
    final last = _result?.last;
    if (last == null || (_result?.checking ?? false)) return TryAgain.nothing;
    return _sender.tryAgainAllowed(last);
  }

  /// Whether **Check what happened** is offered: the outcome is not known.
  bool get mayLookUp {
    final r = _result;
    return r != null && !r.checking && r.last != null && r.last!.result.done == null;
  }

  /// "Slow connection: buttons take about 2 seconds." (contract 8.6).
  bool get slowConnection => session.client.answerTimes.slow;

  /// Keeps an open question in step with the display. Called by the board before it draws.
  void follow(Freshness level, StationStatus? status) {
    if (_choosing && !controlState(AiredControl.playNow, level).enabled) {
      _choosing = false;
      _result = const ResultLine(Words.notSentNotLive, ResultTone.problem);
    }
    final q = _question;
    if (q == null || q.closedLine != null) return;
    q._open.follow(level);
    if (!q._open.mayConfirm) {
      q.closedLine = q._open.line;
      return;
    }
    if (status == null) return;
    final stillThere = q.control == AiredControl.skip
        ? q.item.sameItemAs(Headline.of(status).item)
        : status.next.any(q.item.sameItemAs);
    if (!stillThere) {
      q.closedLine =
          BoardWords.itemGone(itemNamed(q.item, onAir: q.control == AiredControl.skip));
    }
  }

  // ---- Skip this ----

  /// **SKIP THIS** was pressed: ask once, naming the item on air now.
  void askSkip() {
    final status = session.status;
    final item = status == null ? null : Headline.of(status).item;
    if (item == null) {
      _show(const ResultLine(Words.notSentNoItem, ResultTone.problem));
      return;
    }
    _choosing = false;
    _question = BoardQuestion._(AiredControl.skip, item);
    notifyListeners();
  }

  // ---- Play now ----

  /// **PLAY NOW…** was pressed: open the items left in this part of the log.
  void choosePlayNow() {
    _question = null;
    _choosing = true;
    notifyListeners();
  }

  /// An item of the list was picked: ask once, naming it.
  void pickPlayNow(StatusItem item) {
    _choosing = false;
    _question = BoardQuestion._(AiredControl.playNow, item);
    notifyListeners();
  }

  // ---- The question ----

  /// **No**, or **Close** on a question that can no longer be answered.
  void answerNo() {
    _question = null;
    _choosing = false;
    notifyListeners();
  }

  /// **Skip it** / **Play it** / **Send it again**: the deliberate act. The press is made
  /// now and sent at once.
  Future<void> answerYes() async {
    final q = _question;
    if (q == null) return;
    q._open.follow(session.connection.freshness.level);
    if (!q._open.mayConfirm) {
      q.closedLine = q._open.line;
      notifyListeners();
      return;
    }
    if (q.closedLine != null) return;
    _question = null;
    final offer = q.repeat;
    final Press? press;
    if (offer != null) {
      press = _sender.confirmRepeat(offer);
    } else {
      press = _sender.press(_request(q.control, q.item));
    }
    if (press == null) {
      _show(const ResultLine(CoreWords.tooLateToTryAgain, ResultTone.unknown));
      return;
    }
    await _send(press);
  }

  // ---- Stop, Back to log ----

  /// The hold on **STOP** completed.
  Future<void> stopConfirmed() => _sendSafe(
        AiredControl.stop,
        () => CommandRequest.stop(reason: _reason(BoardWords.reasonStop)),
      );

  /// **BACK TO LOG** was tapped: the safe direction never asks.
  Future<void> backToLog() => _sendSafe(
        AiredControl.backToLog,
        () => CommandRequest.resume(reason: _reason(BoardWords.reasonBackToLog)),
      );

  /// A control with no item to name. If the sender offered a repeat of its last press (no
  /// answer came), this confirmation sends that same request id once more; when that is
  /// no longer allowed, it is simply a new press.
  Future<void> _sendSafe(AiredControl control, CommandRequest Function() request) {
    final offer = _repeats.remove(control);
    final repeat = offer == null ? null : _sender.confirmRepeat(offer);
    return _send(repeat ?? _sender.press(request()));
  }

  // ---- After the answer ----

  /// **Try again** on the result line.
  Future<void> tryAgain() async {
    final last = _result?.last;
    if (last == null) return;
    final control = last.press.request.control;
    if (last.tryAgain == TryAgain.newId) {
      // Busy: the sender sends once more with a new id, or says why not.
      _guards[control]!.pressed();
      final future = _sender.tryAgain(last);
      notifyListeners();
      _answered(await future);
      return;
    }
    // No answer: ask Aired's record first; nothing is sent here.
    final left = _left;
    _show(ResultLine(BoardWords.checking, ResultTone.unknown, last: last, checking: true));
    final check = await _sender.checkRepeat(last);
    if (_disposed) return;
    if (left != _left) {
      // The person left the board meanwhile: nothing is offered on their return.
      _show(ResultLine(last.message, ResultTone.unknown, last: last));
      return;
    }
    final found = check.found;
    if (found != null) {
      _show(_lookedUp(found, last));
      return;
    }
    final offer = check.offer;
    if (offer == null) {
      _show(ResultLine(check.message, ResultTone.unknown, last: last));
      return;
    }
    // The same request may be sent once more, after the control's own confirmation.
    if (control == AiredControl.skip || control == AiredControl.playNow) {
      final item = _itemOf(last.press.request);
      if (item == null) {
        // The item is no longer on screen: there is nothing left to send again.
        _show(ResultLine(
          [check.message, BoardWords.nothingLeftToSendAgain].join(Words.space),
          ResultTone.unknown,
        ));
        return;
      }
      // Its confirmation is the question, naming the same item. While it is open the
      // line offers nothing else.
      _choosing = false;
      _question = BoardQuestion._(control, item, repeat: offer);
      _show(ResultLine(check.message, ResultTone.unknown));
    } else {
      _repeats[control] = offer;
      final name = control == AiredControl.stop ? BoardWords.stop : BoardWords.backToLog;
      _show(ResultLine(
        check.message,
        ResultTone.unknown,
        last: last,
        whileRepeatOffered: BoardWords.confirmAgain(name),
      ));
    }
  }

  /// **Check what happened**: reads Aired's record of the request. Sends nothing.
  Future<void> lookUp() async {
    final last = _result?.last;
    if (last == null) return;
    _show(ResultLine(BoardWords.checking, ResultTone.unknown, last: last, checking: true));
    final looked = await _sender.lookUp(last);
    if (_disposed) return;
    _show(_lookedUp(looked, last));
  }

  ResultLine _lookedUp(LookUpResult looked, PressResult last) => switch (looked.outcome) {
        LookedUp.done => ResultLine(looked.message, ResultTone.good),
        LookedUp.notDone => ResultLine(looked.message, ResultTone.problem),
        LookedUp.noRecord ||
        LookedUp.unknown =>
          ResultLine(looked.message, ResultTone.unknown, last: last),
      };

  Future<void> _send(Press press) async {
    final control = press.request.control;
    _guards[control]!.pressed();
    final future = _sender.send(press);
    notifyListeners();
    _answered(await future);
  }

  void _answered(PressResult r) {
    final control = r.press.request.control;
    _guards[control]!.answered(r);
    _repeats.remove(control);
    final ResultTone tone;
    if (r.result.done == null) {
      tone = ResultTone.unknown;
    } else if (r.accepted || r.result.done == true) {
      tone = ResultTone.good;
    } else {
      tone = ResultTone.problem;
    }
    final follows = r.tryAgain != TryAgain.nothing || r.result.done == null;
    _show(ResultLine(r.message, tone, last: follows ? r : null));
  }

  CommandRequest _request(AiredControl control, StatusItem item) =>
      control == AiredControl.skip
          ? CommandRequest.skip(item, reason: _reason(BoardWords.reasonSkip))
          : CommandRequest.playNow(
              itemId: item.itemId,
              logDate: item.logDate,
              reason: _reason(BoardWords.reasonPlayNow),
            );

  /// The item a skip or play-now request named, as the screen knows it now.
  StatusItem? _itemOf(CommandRequest request) {
    final id = request.fields['item_id']; // not shown
    final date = request.fields['log_date']; // not shown
    if (id is! String || date is! String) return null;
    final status = session.status;
    if (status == null) return null;
    for (final item in [?status.now, ...status.next]) {
      if (item.itemId == id && item.logDate == date) return item;
    }
    return null;
  }

  /// The fixed, true reason sent with an on-air button (contract 9.5).
  String _reason(String control) => Words.fixedReason(control, session.screenName);

  /// The live connection says the link between what was on screen and now is broken: the
  /// app was hidden or shown, the device's clock jumped, or the display went live or not
  /// live. An open question can no longer be answered Yes, whatever the screen has drawn.
  void _interrupted(Interruption kind) {
    if (_disposed) return;
    var changed = _repeats.isNotEmpty;
    _repeats.clear();
    final q = _question;
    if (q != null && q.closedLine == null) {
      q._open.follow(Freshness.notLive);
      q.closedLine = Words.notSentNotLive;
      changed = true;
    }
    if (_choosing) {
      _choosing = false;
      _result = const ResultLine(Words.notSentNotLive, ResultTone.problem);
      changed = true;
    }
    if (changed) _notifyWhenSafe();
  }

  /// Tells the screens, but never in the middle of a build: the connection can notice
  /// that it stopped being live while some screen is being built (reading the staleness
  /// is what notices it). What the controller holds has already changed; only the redraw
  /// waits for the frame to end.
  void _notifyWhenSafe() {
    final binding = SchedulerBinding.instance;
    if (binding.schedulerPhase == SchedulerPhase.persistentCallbacks) {
      binding.addPostFrameCallback((_) {
        if (!_disposed) notifyListeners();
      });
      // Make sure another frame follows, to draw what changed.
      binding.scheduleFrame();
    } else {
      notifyListeners();
    }
  }

  void _leftScreen() {
    _left++;
    // The sender has already killed every Try again and unsent press; close what is open.
    _question = null;
    _choosing = false;
    _repeats.clear();
    if (!_disposed) _notifyWhenSafe();
  }

  void _show(ResultLine line) {
    _result = line;
    if (!_disposed) notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    session.removeLeftScreenListener(_leftScreen);
    session.connection.removeInterruptionListener(_interrupted);
    super.dispose();
  }
}
