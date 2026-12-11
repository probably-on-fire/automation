import '../../words/words.dart';
import '../core_words.dart';
import '../api/api_client.dart';
import '../api/api_result.dart';
import '../live/freshness.dart';
import '../live/screen_rules.dart';
import '../models/answers.dart';
import 'command_request.dart';
import 'request_id.dart';
import '../time/clock.dart';

/// One press of a button: its own request id, made at the moment of the press, kept for
/// the life of that press (contract 10, rule 1; design 9.3), and the moment of the press on
/// the steady clock, which bounds how long it may be tried again with the same id.
class Press {
  const Press(this.requestId, this.request, {this.pressedAt = Duration.zero});
  final String requestId;
  final CommandRequest request;

  /// When it was pressed, on the device's steady clock.
  final Duration pressedAt;
}

/// What **Try again** may send after a result (contract 10, the table of rule 4).
enum TryAgain {
  /// Nothing: done, refused, waiting for a person, or unknown after a 500 (the person looks
  /// at the status and presses again, which is a new press with a new id).
  nothing,

  /// The same id: no answer came, so the outcome is unknown. Repeating the same id only
  /// asks Aired what happened to it: Aired answers the first result if it had done it, and
  /// does it once if it had not. Allowed only inside [CommandSender.sameIdWindow].
  sameId,

  /// A new id: Aired said it was busy and did nothing (503). Once per such answer.
  newId,
}

class PressResult {
  const PressResult(this.press, this.result);
  final Press press;
  final ApiResult<CommandAnswer> result;

  /// The sentence to show, exactly: Aired's own, or the app's for no answer.
  String get message => result.message;

  /// What the table allows after this result, before time is taken into account (the
  /// sender's [CommandSender.tryAgainAllowed] adds that).
  TryAgain get tryAgain => switch (result) {
        ApiNoAnswer() => TryAgain.sameId,
        ApiBusy() => TryAgain.newId,
        _ => TryAgain.nothing,
      };

  /// No answer came: Aired may or may not have done it. The only thing that may follow is
  /// asking Aired with the same id (review C1).
  bool get outcomeUnknown => result is ApiNoAnswer<CommandAnswer>;

  /// Aired accepted it (200; a repeat of an earlier answer included).
  bool get accepted => result is ApiOk<CommandAnswer>;
}

/// Sends commands for one station, by the rules of contract 10 and design 9.2 and 9.3.
///
/// - A command whose control is off at this staleness level is **not sent**, and the press
///   answers "Not sent: the display is not live." Nothing is queued: a command that could
///   not be sent is never sent later on its own.
/// - It never sends again by itself. [tryAgain] sends again only when the person presses
///   **Try again**, with the same id or a new one as the table says.
/// - It enforces, whatever the screen does (review I6):
///   - one press, one send: a press already sent is never sent by [send] again;
///   - off until answered: while a control has a send in flight, any other send for that
///     control (a double tap, a second press, a Try again) is refused, not sent;
///   - a new-id Try again happens at most once per "busy" answer;
///   - a same-id Try again only within [sameIdWindow] of the press (review I1), safely inside
///     Aired's 10-minute memory of request ids; after it the press is dead, and the person
///     makes a new press, with its full confirmation.
class CommandSender {
  CommandSender({
    required this.client,
    required this.station,
    required this.freshness,
    required this.labelSourceApp,
    RequestIdMaker? ids,
    MonotonicClock? clock,
  })  : _ids = ids ?? RequestIdMaker(),
        _clock = clock ?? StopwatchClock();

  /// How long after a press it may be tried again with the same id. Aired remembers ids for
  /// 10 minutes (contract 10); one minute keeps a wide margin for clocks, a Try again sent
  /// near the end, and Aired restarting.
  static const Duration sameIdWindow = Duration(seconds: 60);

  final AiredApiClient client;
  final String station;

  /// The station's staleness level now (from its `LiveConnection`).
  final Freshness Function() freshness;

  /// Whether this Aired lists `roles` (`AiredAbilities.mayLabelSourceApp`).
  final bool Function() labelSourceApp;
  final RequestIdMaker _ids;
  final MonotonicClock _clock;

  /// Request ids sent at least once.
  final Set<String> _sent = {};

  /// Controls with a send in flight.
  final Set<AiredControl> _inFlight = {};

  /// "Busy" answers already tried again with a new id.
  final Expando<bool> _retriedNewId = Expando('retried');

  /// A new press of [request]: a new request id, made now, and the moment of the press.
  Press press(CommandRequest request) => Press(_ids.next(), request, pressedAt: _clock.elapsed);

  /// Whether [control] has a send in flight: its button is off until the answer comes.
  bool waiting(AiredControl control) => _inFlight.contains(control);

  /// Sends [press] once, if its control is on now. A press already sent is refused: only
  /// [tryAgain] repeats one.
  Future<PressResult> send(Press press) {
    if (_sent.contains(press.requestId)) {
      return Future.value(PressResult(press, const ApiNotSent(CoreWords.alreadySent)));
    }
    return _deliver(press);
  }

  /// What **Try again** would do after [last] now: the table, and then the time limit and
  /// the once-only rule.
  TryAgain tryAgainAllowed(PressResult last) {
    switch (last.tryAgain) {
      case TryAgain.sameId:
        return _clock.elapsed - last.press.pressedAt < sameIdWindow
            ? TryAgain.sameId
            : TryAgain.nothing;
      case TryAgain.newId:
        return (_retriedNewId[last] ?? false) ? TryAgain.nothing : TryAgain.newId;
      case TryAgain.nothing:
        return TryAgain.nothing;
    }
  }

  /// **Try again** after [last]: the same id after no answer (within [sameIdWindow]), a new
  /// id after "busy" (once), and otherwise nothing: an answer that says why, never a send.
  Future<PressResult> tryAgain(PressResult last) {
    switch (last.tryAgain) {
      case TryAgain.sameId:
        if (_clock.elapsed - last.press.pressedAt >= sameIdWindow) {
          return Future.value(
            PressResult(last.press, const ApiNotSent(CoreWords.tooLateToTryAgain)),
          );
        }
        return _deliver(last.press);
      case TryAgain.newId:
        if (_retriedNewId[last] ?? false) {
          return Future.value(
            PressResult(last.press, const ApiNotSent(CoreWords.alreadyTriedAgain)),
          );
        }
        if (_inFlight.contains(last.press.request.control)) {
          return Future.value(PressResult(last.press, const ApiNotSent(CoreWords.stillWaiting)));
        }
        _retriedNewId[last] = true;
        return send(press(last.press.request));
      case TryAgain.nothing:
        return Future.value(
          PressResult(last.press, const ApiNotSent(CoreWords.nothingToTryAgain)),
        );
    }
  }

  Future<PressResult> _deliver(Press press) async {
    final control = press.request.control;
    if (_inFlight.contains(control)) {
      return PressResult(press, const ApiNotSent(CoreWords.stillWaiting));
    }
    final level = freshness();
    if (level == Freshness.signedOut) {
      return PressResult(press, const ApiNotSent(Words.notSentSignedOut));
    }
    if (!controlState(control, level).enabled) {
      return PressResult(press, const ApiNotSent(Words.notSentNotLive));
    }
    final problem = press.request.problem;
    if (problem != null) return PressResult(press, ApiNotSent(problem));
    _inFlight.add(control);
    _sent.add(press.requestId);
    try {
      final result = await client.postCommand(
        station,
        press.request.body(requestId: press.requestId, labelSourceApp: labelSourceApp()),
      );
      return PressResult(press, result);
    } on Object {
      // The client never throws; if it ever did, the outcome is unknown, as for no answer.
      return PressResult(
        press,
        ApiNoAnswer(NoAnswerKind.connectionFailed, address: client.address.text, forCommand: true),
      );
    } finally {
      _inFlight.remove(control);
    }
  }
}
