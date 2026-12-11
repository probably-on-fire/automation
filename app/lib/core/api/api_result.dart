import '../../words/words.dart';
import '../models/answers.dart';

/// What came back from one request to Aired. The API client never throws to a screen: every
/// outcome is one of these, each with a [message] in plain words to show as it is.
///
/// The kinds follow contract 2.3 and the table of section 10 ("What came back / Was it done?
/// / Try again sends"): a screen decides from the kind first, the `code` second, never from
/// the words.
sealed class ApiResult<T> {
  const ApiResult();

  /// What to show a person.
  String get message;

  /// Whether Aired carried it out: true, false, or null for "it may or may not have been".
  bool? get done;
}

/// 200: Aired answered and (for a command) did it.
final class ApiOk<T> extends ApiResult<T> {
  const ApiOk(this.value, {this.status = 200});
  final T value;
  final int status;

  @override
  String get message => switch (value) {
        CommandAnswer(:final detail) => Words.airedAnswered(detail),
        _ => '',
      };

  @override
  bool? get done => true;
}

/// 202: nothing done yet; a person at the station is being asked (contract 12, 18).
final class ApiAsked<T> extends ApiResult<T> {
  const ApiAsked(this.asked);
  final CommandAsked asked;

  @override
  String get message => asked.say;

  @override
  bool? get done => false;
}

/// 400, 403, 404, 405, 409, 410, 411, 413, 421, 422, 426, 429, 431, 501, 505: Aired did not do
/// it and says why. Try again only on a new press, with a new request id.
final class ApiRefused<T> extends ApiResult<T> {
  const ApiRefused(this.status, this.body);
  final int status;

  /// Null when the answer carried no readable error sentence.
  final ErrorBody? body;
  String? get code => body?.code;

  @override
  String get message => body?.error ?? Words.httpStatusOnly(status);

  @override
  bool? get done => false;
}

/// 503: Aired was busy, the status was not ready or too old, or a command was not taken in
/// time. Not done, and never will be: Try again sends a **new** id.
final class ApiBusy<T> extends ApiResult<T> {
  const ApiBusy(this.body);
  final ErrorBody? body;

  @override
  String get message => body?.error ?? Words.busy;

  @override
  bool? get done => false;
}

/// 500: Aired failed while carrying it out; it may or may not have been done. Nothing is
/// sent again by itself.
final class ApiFailed<T> extends ApiResult<T> {
  const ApiFailed(this.body);
  final ErrorBody? body;

  @override
  String get message => body?.error ?? Words.failedMaybeDone;

  @override
  bool? get done => null;
}

/// 401: the key is not known. The screen is signed out (contract 8.2).
final class ApiSignedOut<T> extends ApiResult<T> {
  const ApiSignedOut(this.body);
  final ErrorBody? body;

  @override
  String get message => Words.notSentSignedOut;

  @override
  bool? get done => false;
}

/// Why no answer came.
enum NoAnswerKind {
  /// Nothing within the time allowed (10 s for a command).
  timedOut,

  /// The connection could not be made or broke.
  connectionFailed,
}

/// No answer: it may or may not have been done. For a command, Try again sends the **same**
/// id (Aired answers the first result if it had been done).
final class ApiNoAnswer<T> extends ApiResult<T> {
  const ApiNoAnswer(this.kind, {required this.address, required this.forCommand});
  final NoAnswerKind kind;
  final String address;
  final bool forCommand;

  @override
  String get message => forCommand ? Words.noAnswer : Words.cannotReachAired(address);

  @override
  bool? get done => forCommand ? null : false;
}

/// Aired answered, but not in a shape this app can read (a [problem] for the logs).
final class ApiUnreadable<T> extends ApiResult<T> {
  const ApiUnreadable(this.status, this.problem);
  final int status;
  final String problem;

  @override
  String get message => Words.answerUnreadable;

  /// A 200 to a command that could not be read was still done.
  @override
  bool? get done => status >= 200 && status < 300 ? true : null;
}

/// The app did not send it (a bad value, or the display is not live). Nothing reached Aired.
final class ApiNotSent<T> extends ApiResult<T> {
  const ApiNotSent(this.message);

  @override
  final String message;

  @override
  bool? get done => false;
}
