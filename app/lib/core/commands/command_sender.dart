import '../../words/words.dart';
import '../api/api_client.dart';
import '../api/api_result.dart';
import '../live/freshness.dart';
import '../live/screen_rules.dart';
import '../models/answers.dart';
import 'command_request.dart';
import 'request_id.dart';

/// One press of a button: its own request id, made at the moment of the press, kept for
/// the life of that press (contract 10, rule 1; design 9.3).
class Press {
  const Press(this.requestId, this.request);
  final String requestId;
  final CommandRequest request;
}

/// What **Try again** may send after a result (contract 10, the table of rule 4).
enum TryAgain {
  /// Nothing: done, refused, waiting for a person, or unknown after a 500 (the person looks
  /// at the status and presses again, which is a new press with a new id).
  nothing,

  /// The same id: no answer came, so Aired answers the first result if it had done it.
  sameId,

  /// A new id: Aired said it was busy and did nothing (503).
  newId,
}

class PressResult {
  const PressResult(this.press, this.result);
  final Press press;
  final ApiResult<CommandAnswer> result;

  /// The sentence to show, exactly: Aired's own, or the app's for no answer.
  String get message => result.message;

  TryAgain get tryAgain => switch (result) {
        ApiNoAnswer() => TryAgain.sameId,
        ApiBusy() => TryAgain.newId,
        _ => TryAgain.nothing,
      };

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
class CommandSender {
  CommandSender({
    required this.client,
    required this.station,
    required this.freshness,
    required this.labelSourceApp,
    RequestIdMaker? ids,
  }) : _ids = ids ?? RequestIdMaker();

  final AiredApiClient client;
  final String station;

  /// The station's staleness level now (from its `LiveConnection`).
  final Freshness Function() freshness;

  /// Whether this Aired lists `roles` (`AiredAbilities.mayLabelSourceApp`).
  final bool Function() labelSourceApp;
  final RequestIdMaker _ids;

  /// A new press of [request]: a new request id, made now.
  Press press(CommandRequest request) => Press(_ids.next(), request);

  /// Sends [press] once, if its control is on now.
  Future<PressResult> send(Press press) async {
    final level = freshness();
    if (level == Freshness.signedOut) {
      return PressResult(press, const ApiNotSent(Words.notSentSignedOut));
    }
    if (!controlState(press.request.control, level).enabled) {
      return PressResult(press, const ApiNotSent(Words.notSentNotLive));
    }
    final problem = press.request.problem;
    if (problem != null) return PressResult(press, ApiNotSent(problem));
    final result = await client.postCommand(
      station,
      press.request.body(requestId: press.requestId, labelSourceApp: labelSourceApp()),
    );
    return PressResult(press, result);
  }

  /// **Try again** after [last]: the same id after no answer, a new id after "busy", and
  /// nothing otherwise (then null: the button offers no Try again).
  Future<PressResult?> tryAgain(PressResult last) async => switch (last.tryAgain) {
        TryAgain.sameId => send(last.press),
        TryAgain.newId => send(press(last.press.request)),
        TryAgain.nothing => null,
      };
}
