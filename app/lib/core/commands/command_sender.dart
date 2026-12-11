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

/// One deliberate act that may send a command once: a press, or a confirmed repeat of an
/// earlier press with the same request id (contract 10, rule 1; design 9.3).
///
/// It carries the moment of the act on both clocks, so time asleep counts, and the sender's
/// epoch, so any interruption kills it.
class Press {
  Press(
    this.requestId,
    this.request, {
    this.pressedAt = Duration.zero,
    DateTime? pressedWall,
    this.epoch = 0,
    this.attempt = 1,
    Duration? idMadeAt,
    DateTime? idMadeWall,
  })  : pressedWall = pressedWall ?? DateTime.utc(0),
        idMadeAt = idMadeAt ?? pressedAt,
        idMadeWall = idMadeWall ?? pressedWall ?? DateTime.utc(0);

  final String requestId;
  final CommandRequest request;

  /// When the act (the press, or the confirmation of a repeat) happened, steady clock.
  final Duration pressedAt;

  /// The same moment on the wall clock (which keeps counting while asleep).
  final DateTime pressedWall;

  /// The sender's epoch at the act; every interruption moves the epoch on.
  final int epoch;

  /// 1 for the press; 2, 3, … for confirmed repeats of the same request id.
  final int attempt;

  /// When the request id was first made: bounds every repeat by Aired's memory of ids.
  final Duration idMadeAt;
  final DateTime idMadeWall;

  bool get isRepeat => attempt > 1;
}

/// What may follow a result (contract 10, the table of rule 4).
enum TryAgain {
  /// Nothing: done, refused, waiting for a person, unknown after a 500, or too late.
  nothing,

  /// No answer came. A repeat with the same id may be offered ([CommandSender.checkRepeat]):
  /// it is a send like any other, so it needs the control's own confirmation again.
  sameId,

  /// Aired said it was busy and did nothing (503). [CommandSender.tryAgain] sends once
  /// with a new id, inside [CommandSender.freshActionWindow] of the answer.
  newId,
}

class PressResult {
  PressResult(
    this.press,
    this.result, {
    this.answeredAt = Duration.zero,
    DateTime? answeredWall,
    this.epoch = 0,
  }) : answeredWall = answeredWall ?? DateTime.utc(0);

  final Press press;
  final ApiResult<CommandAnswer> result;
  final Duration answeredAt;
  final DateTime answeredWall;

  /// The sender's epoch when the answer came: an interruption since kills what follows.
  final int epoch;

  /// The sentence to show, exactly: Aired's own, or the app's for no answer.
  String get message => result.message;

  /// What the table allows after this result, before time, the screen and interruptions
  /// are taken into account ([CommandSender.tryAgainAllowed] adds them).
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

/// What Aired's audit says about a request id.
enum LookedUp {
  /// Aired did it.
  done,

  /// Aired received it and did not do it (refused or expired).
  notDone,

  /// Aired has no record of it. Not a guarantee: the audit keeps the last 500 commands,
  /// and a crash part way may leave no line (review R7).
  noRecord,

  /// Still unknown: the audit could not be read, or the request could still arrive.
  unknown,
}

class LookUpResult {
  const LookUpResult(this.outcome, this.message);
  final LookedUp outcome;

  /// The sentence to show.
  final String message;
}

/// A repeat with the same id that the sender would allow now. The screen asks for the
/// control's own confirmation (the hold for Stop, …), then calls
/// [CommandSender.confirmRepeat] once.
class RepeatOffer {
  RepeatOffer._(this.result);
  final PressResult result;
  bool _taken = false;
}

/// What [CommandSender.checkRepeat] found.
class RepeatCheck {
  const RepeatCheck({this.found, this.offer, required this.message});

  /// The audit already shows the request: the real outcome. Nothing is offered.
  final LookUpResult? found;

  /// A repeat that may be confirmed; null when none is allowed.
  final RepeatOffer? offer;

  /// The sentence to show.
  final String message;
}

/// Sends commands for one station, by the rules of contract 10 and design 9.2 and 9.3.
///
/// **No on-air command is ever sent more than a few seconds after a deliberate human action,
/// by any path.** Every path that ends in `POST …/commands` goes through [send]:
///
/// | Path | Bound | Used | Killed by |
/// |---|---|---|---|
/// | a press | sent within [freshActionWindow] of the press | once | any [Interruption] |
/// | a same-id repeat ([checkRepeat], [confirmRepeat]) | offered only within [sameIdWindow] of the id's first press, while live; sent within [freshActionWindow] of its own confirmation | once per confirmation | any [Interruption] since the failure or the confirmation |
/// | a new-id Try again after busy ([tryAgain]) | within [freshActionWindow] of the answer, then as a press | once per busy answer | any [Interruption] |
///
/// Times are the larger of the wall clock and the steady clock, so time asleep counts. Off
/// until answered: while a control has a send in flight, any other send for it is refused.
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

  /// How long after a request id was made a repeat with it may be offered. Aired remembers
  /// ids for 10 minutes (contract 10); one minute keeps a wide margin.
  static const Duration sameIdWindow = Duration(seconds: 60);

  /// How long a deliberate act stays good for sending, and how long a "busy" answer may be
  /// tried again. The answer wait (design 9.3); never more than 10 s.
  static const Duration freshActionWindow = Duration(seconds: 10);

  /// From the start of a send, the longest before Aired could record it: the client's
  /// deadline aborts it, Aired takes a request whole within 5 s of the connection and then
  /// up to 2 s to act, plus a margin (review R1).
  Duration get mayStillArriveFor => client.timeout + const Duration(seconds: 10);

  final AiredApiClient client;
  final String station;

  /// The station's staleness level now (from its `LiveConnection`).
  final Freshness Function() freshness;

  /// Whether this Aired lists `roles` (`AiredAbilities.mayLabelSourceApp`).
  final bool Function() labelSourceApp;
  final RequestIdMaker _ids;
  final MonotonicClock _clock;
  final WallClock _wall;

  /// Moved on by every interruption: everything made before it is dead.
  int _epoch = 0;

  /// Acts used: `requestId#attempt`.
  final Set<String> _used = {};

  /// Controls with a send in flight, and request ids being sent now.
  final Set<AiredControl> _inFlight = {};
  final Set<String> _idsInFlight = {};

  /// When each request id was last sent (start of the send), on both clocks.
  final Map<String, (Duration, DateTime)> _lastSent = {};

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

  /// Something broke the link between the person and the picture: a suspend, a resume, a
  /// clock jump, the screen going live or not live, leaving the screen. Every unsent press,
  /// every offer, every Try again made before it is dead (reviews N1, N2, R2, R4).
  void interrupted(Interruption kind) => _epoch++;

  /// Follows [connection]'s interruptions (suspend, resume, clock jump, staleness change).
  void follow(LiveConnection connection) => connection.addInterruptionListener(interrupted);

  /// Time since [steady]/[wall]: the larger of the two clocks.
  Duration _since(Duration steady, DateTime wall) {
    final bySteady = _clock.elapsed - steady;
    final byWall = _wall().difference(wall);
    return byWall > bySteady ? byWall : bySteady;
  }

  /// Sends [press] once. An act is used once, whatever happens: one refused (not live,
  /// still waiting, a bad value, too old) is never sent later (review N7).
  Future<PressResult> send(Press press) {
    if (!_used.add('${press.requestId}#${press.attempt}')) {
      return Future.value(_result(press, const ApiNotSent(CoreWords.alreadyUsed)));
    }
    if (press.epoch != _epoch || _since(press.pressedAt, press.pressedWall) > freshActionWindow) {
      return Future.value(_result(press, const ApiNotSent(CoreWords.pressTooOld)));
    }
    if (press.isRepeat) {
      if (_since(press.idMadeAt, press.idMadeWall) >= sameIdWindow) {
        return Future.value(_result(press, const ApiNotSent(CoreWords.tooLateToTryAgain)));
      }
      if (!freshness().isLive) {
        return Future.value(_result(press, const ApiNotSent(Words.notSentNotLive)));
      }
    }
    return _deliver(press);
  }

  /// What may follow [last] now.
  TryAgain tryAgainAllowed(PressResult last) {
    if (last.epoch != _epoch) return TryAgain.nothing;
    switch (last.tryAgain) {
      case TryAgain.sameId:
        return _since(last.press.idMadeAt, last.press.idMadeWall) < sameIdWindow &&
                freshness().isLive &&
                !_idsInFlight.contains(last.press.requestId)
            ? TryAgain.sameId
            : TryAgain.nothing;
      case TryAgain.newId:
        return !(_retriedNewId[last] ?? false) &&
                _since(last.answeredAt, last.answeredWall) < freshActionWindow
            ? TryAgain.newId
            : TryAgain.nothing;
      case TryAgain.nothing:
        return TryAgain.nothing;
    }
  }

  /// After no answer: first asks Aired's audit (sending nothing). If it shows the request,
  /// that is the outcome and nothing is offered; otherwise, if a same-id repeat is allowed
  /// now, it is offered, to be confirmed like the control itself (controller ruling R2).
  Future<RepeatCheck> checkRepeat(PressResult last) async {
    if (last.tryAgain != TryAgain.sameId) {
      return const RepeatCheck(message: CoreWords.nothingToTryAgain);
    }
    final looked = await lookUp(last);
    if (looked.outcome == LookedUp.done || looked.outcome == LookedUp.notDone) {
      return RepeatCheck(found: looked, message: looked.message);
    }
    if (tryAgainAllowed(last) != TryAgain.sameId) {
      return RepeatCheck(message: looked.outcome == LookedUp.noRecord
          ? looked.message
          : CoreWords.tooLateToTryAgain);
    }
    return RepeatCheck(offer: RepeatOffer._(last), message: looked.message);
  }

  /// The person confirmed [offer] (the control's own confirmation, done now): the act that
  /// sends the same request id once more. Null when it is no longer allowed, or the offer was
  /// already confirmed once.
  Press? confirmRepeat(RepeatOffer offer) {
    final last = offer.result;
    if (offer._taken || tryAgainAllowed(last) != TryAgain.sameId) return null;
    offer._taken = true;
    return Press(
      last.press.requestId,
      last.press.request,
      pressedAt: _clock.elapsed,
      pressedWall: _wall(),
      epoch: _epoch,
      attempt: last.press.attempt + 1,
      idMadeAt: last.press.idMadeAt,
      idMadeWall: last.press.idMadeWall,
    );
  }

  /// **Try again** after "busy" (503): a new press with a new id, once, inside
  /// [freshActionWindow] of the answer. Never a same-id repeat: that needs [checkRepeat] and
  /// a confirmation. Otherwise an answer that says why, never a send.
  Future<PressResult> tryAgain(PressResult last) {
    if (last.tryAgain == TryAgain.sameId) {
      return Future.value(_result(last.press, const ApiNotSent(CoreWords.confirmToRepeat)));
    }
    if (tryAgainAllowed(last) == TryAgain.newId) {
      if (_inFlight.contains(last.press.request.control)) {
        return Future.value(_result(last.press, const ApiNotSent(CoreWords.stillWaiting)));
      }
      _retriedNewId[last] = true;
      return send(press(last.press.request));
    }
    final why = switch (last.tryAgain) {
      TryAgain.newId when _retriedNewId[last] ?? false => CoreWords.alreadyTriedAgain,
      TryAgain.newId => CoreWords.pressTooOld,
      _ => CoreWords.nothingToTryAgain,
    };
    return Future.value(_result(last.press, ApiNotSent(why)));
  }

  /// Asks Aired's audit what happened to [last]'s request id. Sends nothing, so it is
  /// allowed at any time (review N4). "No record" only once no send of that id is in flight
  /// and the last one can no longer arrive (review R1), and worded as no record (R7).
  Future<LookUpResult> lookUp(PressResult last) async {
    final id = last.press.requestId;
    final ApiResult<List<AuditLine>> audit;
    try {
      audit = await client.audit(station);
    } on Object {
      return const LookUpResult(LookedUp.unknown, Words.noAnswer);
    }
    if (audit is! ApiOk<List<AuditLine>>) {
      return const LookUpResult(LookedUp.unknown, Words.noAnswer);
    }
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
    final sent = _lastSent[id];
    if (_idsInFlight.contains(id) || (sent != null && _since(sent.$1, sent.$2) < mayStillArriveFor)) {
      return const LookUpResult(LookedUp.unknown, Words.noAnswer);
    }
    return const LookUpResult(LookedUp.noRecord, CoreWords.lookedUpNoRecord);
  }

  PressResult _result(Press press, ApiResult<CommandAnswer> result) => PressResult(
        press,
        result,
        answeredAt: _clock.elapsed,
        answeredWall: _wall(),
        epoch: _epoch,
      );

  Future<PressResult> _deliver(Press press) async {
    final control = press.request.control;
    if (_inFlight.contains(control) || _idsInFlight.contains(press.requestId)) {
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
    _idsInFlight.add(press.requestId);
    _lastSent[press.requestId] = (_clock.elapsed, _wall());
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
      _idsInFlight.remove(press.requestId);
    }
  }
}
