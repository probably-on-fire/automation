import '../../words/words.dart';
import '../api/api_client.dart';
import '../api/api_result.dart';
import '../core_words.dart';
import '../live/freshness.dart';
import '../live/interruption.dart';
import '../live/live_connection.dart';
import '../live/screen_rules.dart';
import '../models/answers.dart';
import '../models/audit.dart';
import '../time/clock.dart';
import 'command_request.dart';
import 'request_id.dart';

/// One press of a button: its own request id, made at the moment of the press, kept for
/// the life of that press (contract 10, rule 1; design 9.3). It carries the moment of the
/// press on both clocks, so time asleep counts (review N1), and the sender's epoch, so an
/// interruption kills it.
class Press {
  Press(
    this.requestId,
    this.request, {
    this.pressedAt = Duration.zero,
    DateTime? pressedWall,
    this.epoch = 0,
  }) : pressedWall = pressedWall ?? DateTime.utc(0);

  final String requestId;
  final CommandRequest request;

  /// When it was pressed, on the device's steady clock.
  final Duration pressedAt;

  /// When it was pressed, on the device's wall clock (which keeps counting while asleep).
  final DateTime pressedWall;

  /// The sender's epoch at the press; a suspend or clock jump moves the epoch on.
  final int epoch;
}

/// What **Try again** may send after a result (contract 10, the table of rule 4).
enum TryAgain {
  /// Nothing: done, refused, waiting for a person, unknown after a 500, or too late.
  nothing,

  /// The same id: no answer came, so the outcome is unknown. Repeating the same id only
  /// asks Aired what happened to it. Only inside [CommandSender.sameIdWindow] and with no
  /// interruption since the press.
  sameId,

  /// A new id: Aired said it was busy and did nothing (503). Once, inside
  /// [CommandSender.freshActionWindow] of that answer, with nothing changed since.
  newId,
}

class PressResult {
  PressResult(
    this.press,
    this.result, {
    this.answeredAt = Duration.zero,
    DateTime? answeredWall,
    this.newIdEpoch = 0,
  }) : answeredWall = answeredWall ?? DateTime.utc(0);

  final Press press;
  final ApiResult<CommandAnswer> result;
  final Duration answeredAt;
  final DateTime answeredWall;

  /// The sender's new-id epoch when the answer came.
  final int newIdEpoch;

  /// The sentence to show, exactly: Aired's own, or the app's for no answer.
  String get message => result.message;

  /// What the table allows after this result, before time and interruptions are taken
  /// into account ([CommandSender.tryAgainAllowed] adds them).
  TryAgain get tryAgain => switch (result) {
        ApiNoAnswer() => TryAgain.sameId,
        ApiBusy() => TryAgain.newId,
        _ => TryAgain.nothing,
      };

  /// No answer came: Aired may or may not have done it.
  bool get outcomeUnknown => result is ApiNoAnswer<CommandAnswer>;

  /// Aired accepted it (200; a repeat of an earlier answer included).
  bool get accepted => result is ApiOk<CommandAnswer>;
}

/// What Aired's audit says happened to a press whose answer never came (review N4).
enum LookedUp {
  /// Aired did it.
  done,

  /// Aired received it and did not do it (refused or expired).
  notDone,

  /// Aired has no record of it.
  notReceived,

  /// The audit could not be read: still unknown.
  unknown,
}

class LookUpResult {
  const LookUpResult(this.outcome, this.message);
  final LookedUp outcome;

  /// The sentence to show.
  final String message;
}

/// Sends commands for one station, by the rules of contract 10 and design 9.2 and 9.3.
///
/// **No on-air command is ever sent more than a few seconds after a deliberate human action,
/// by any path** (fix round 2). So:
/// - a press is sent only within [freshActionWindow] of being made, and with no
///   interruption since; a press is used once, whatever happened to it (review N7);
/// - Try again with the same id (no answer) only within [sameIdWindow] of the press,
///   measured on the wall clock and the steady clock, the larger (review N1), and never
///   after a suspend, resume or clock jump;
/// - Try again with a new id (busy) once, within [freshActionWindow] of the answer, and
///   never after any [Interruption] (review N2);
/// - off until answered: while a control has a send in flight, any other send for that
///   control is refused;
/// - after the window, the person makes a new press with its full confirmation.
///
/// It never sends again by itself and never queues.
class CommandSender {
  CommandSender({
    required this.client,
    required this.station,
    required this.freshness,
    required this.labelSourceApp,
    RequestIdMaker? ids,
    MonotonicClock? clock,
    WallClock? wallClock,
  })  : _ids = ids ?? RequestIdMaker(),
        _clock = clock ?? StopwatchClock(),
        _wall = wallClock ?? DateTime.now;

  /// How long after a press it may be tried again with the same id. Aired remembers ids for
  /// 10 minutes (contract 10); one minute keeps a wide margin.
  static const Duration sameIdWindow = Duration(seconds: 60);

  /// How long a deliberate action stays good for sending: a press must be sent within it,
  /// and a "busy" answer may be tried again with a new id only within it. The same as the
  /// answer wait (design 9.3), and never more than 10 s.
  static const Duration freshActionWindow = Duration(seconds: 10);

  /// After this long from the press, a request that is not in Aired's record can no longer
  /// arrive: the 10 s deadline aborts it, and Aired refuses a request not whole within 5 s.
  static const Duration lookUpSettledAfter = Duration(seconds: 20);

  final AiredApiClient client;
  final String station;

  /// The station's staleness level now (from its `LiveConnection`).
  final Freshness Function() freshness;

  /// Whether this Aired lists `roles` (`AiredAbilities.mayLabelSourceApp`).
  final bool Function() labelSourceApp;
  final RequestIdMaker _ids;
  final MonotonicClock _clock;
  final WallClock _wall;

  /// Moved on by a suspend, resume or clock jump: every earlier press is dead.
  int _epoch = 0;

  /// Moved on by any interruption: every earlier "busy" Try again is dead.
  int _newIdEpoch = 0;

  /// Request ids used (sent, or refused before sending).
  final Set<String> _used = {};

  /// Controls with a send in flight.
  final Set<AiredControl> _inFlight = {};

  /// "Busy" answers already tried again with a new id.
  final Expando<bool> _retriedNewId = Expando('retried');

  /// A new press of [request]: a new request id, made now.
  Press press(CommandRequest request) => Press(
        _ids.next(),
        request,
        pressedAt: _clock.elapsed,
        pressedWall: _wall(),
        epoch: _epoch,
      );

  /// Whether [control] has a send in flight: its button is off until the answer comes.
  bool waiting(AiredControl control) => _inFlight.contains(control);

  /// Something broke the link between the person and the picture.
  void interrupted(Interruption kind) {
    _newIdEpoch++;
    if (kind.killsEverything) _epoch++;
  }

  /// Follows [connection]'s interruptions (suspend, resume, clock jump, staleness change).
  void follow(LiveConnection connection) => connection.addInterruptionListener(interrupted);

  /// Time since [steady]/[wall]: the larger of the two clocks, so a sleep counts whichever
  /// clock stops in it. A wall clock set back never shortens it.
  Duration _since(Duration steady, DateTime wall) {
    final bySteady = _clock.elapsed - steady;
    final byWall = _wall().difference(wall);
    return byWall > bySteady ? byWall : bySteady;
  }

  /// Sends [press] once. A press is used once, whatever happens: one refused (not live,
  /// still waiting, a bad value, too old) is never sent later; the person presses again.
  Future<PressResult> send(Press press) {
    if (!_used.add(press.requestId)) {
      return Future.value(_result(press, const ApiNotSent(CoreWords.alreadyUsed)));
    }
    if (press.epoch != _epoch || _since(press.pressedAt, press.pressedWall) > freshActionWindow) {
      return Future.value(_result(press, const ApiNotSent(CoreWords.pressTooOld)));
    }
    return _deliver(press);
  }

  /// What **Try again** would do after [last] now.
  TryAgain tryAgainAllowed(PressResult last) {
    final press = last.press;
    switch (last.tryAgain) {
      case TryAgain.sameId:
        return press.epoch == _epoch &&
                _since(press.pressedAt, press.pressedWall) < sameIdWindow
            ? TryAgain.sameId
            : TryAgain.nothing;
      case TryAgain.newId:
        return !(_retriedNewId[last] ?? false) &&
                press.epoch == _epoch &&
                last.newIdEpoch == _newIdEpoch &&
                _since(last.answeredAt, last.answeredWall) < freshActionWindow
            ? TryAgain.newId
            : TryAgain.nothing;
      case TryAgain.nothing:
        return TryAgain.nothing;
    }
  }

  /// **Try again** after [last]: as [tryAgainAllowed] says; otherwise an answer that says
  /// why, never a send.
  Future<PressResult> tryAgain(PressResult last) {
    final allowed = tryAgainAllowed(last);
    switch (allowed) {
      case TryAgain.sameId:
        return _deliver(last.press);
      case TryAgain.newId:
        if (_inFlight.contains(last.press.request.control)) {
          return Future.value(_result(last.press, const ApiNotSent(CoreWords.stillWaiting)));
        }
        _retriedNewId[last] = true;
        return send(press(last.press.request));
      case TryAgain.nothing:
        final why = switch (last.tryAgain) {
          TryAgain.sameId => CoreWords.tooLateToTryAgain,
          TryAgain.newId when _retriedNewId[last] ?? false => CoreWords.alreadyTriedAgain,
          TryAgain.newId => CoreWords.pressTooOld,
          TryAgain.nothing => CoreWords.nothingToTryAgain,
        };
        return Future.value(_result(last.press, ApiNotSent(why)));
    }
  }

  /// After no answer: asks Aired's audit what happened to [last]'s request id. Sends
  /// nothing, so it is allowed at any time (review N4).
  Future<LookUpResult> lookUp(PressResult last) async {
    final ApiResult<List<AuditLine>> audit;
    try {
      audit = await client.audit(station);
    } on Object {
      return const LookUpResult(LookedUp.unknown, Words.noAnswer);
    }
    if (audit is! ApiOk<List<AuditLine>>) {
      return const LookUpResult(LookedUp.unknown, Words.noAnswer);
    }
    final id = last.press.requestId;
    for (final line in audit.value) {
      if (line.requestId != id || line.result == 'duplicate') continue;
      if (line.result == 'done') {
        return LookUpResult(LookedUp.done, CoreWords.lookedUpDone(line.detail));
      }
      if (line.result == 'refused' || line.result == 'expired') {
        return LookUpResult(LookedUp.notDone, CoreWords.lookedUpNotDone(line.error));
      }
      return LookUpResult(LookedUp.unknown, CoreWords.lookedUpOther(line.result));
    }
    // Not in the record. Only once the request can no longer arrive (aborted at 10 s, and
    // Aired refuses a request not whole within 5 s of connecting) is that "not received".
    if (_since(last.press.pressedAt, last.press.pressedWall) < lookUpSettledAfter) {
      return const LookUpResult(LookedUp.unknown, Words.noAnswer);
    }
    return const LookUpResult(LookedUp.notReceived, CoreWords.lookedUpNotReceived);
  }

  PressResult _result(Press press, ApiResult<CommandAnswer> result) => PressResult(
        press,
        result,
        answeredAt: _clock.elapsed,
        answeredWall: _wall(),
        newIdEpoch: _newIdEpoch,
      );

  Future<PressResult> _deliver(Press press) async {
    final control = press.request.control;
    if (_inFlight.contains(control)) {
      return _result(press, const ApiNotSent(CoreWords.stillWaiting));
    }
    final level = freshness();
    if (level == Freshness.signedOut) {
      return _result(press, const ApiNotSent(Words.notSentSignedOut));
    }
    if (!controlState(control, level).enabled) {
      return _result(press, const ApiNotSent(Words.notSentNotLive));
    }
    final problem = press.request.problem;
    if (problem != null) return _result(press, ApiNotSent(problem));
    _inFlight.add(control);
    try {
      final result = await client.postCommand(
        station,
        press.request.body(requestId: press.requestId, labelSourceApp: labelSourceApp()),
      );
      return _result(press, result);
    } on Object {
      return _result(
        press,
        ApiNoAnswer(NoAnswerKind.connectionFailed, address: client.address.text, forCommand: true),
      );
    } finally {
      _inFlight.remove(control);
    }
  }
}
