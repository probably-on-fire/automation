import 'dart:async';
import 'dart:convert';

import 'package:http/http.dart' as http;

import '../../words/words.dart';
import '../core_words.dart';
import '../json/json_fields.dart';
import '../models/aired.dart';
import '../models/alarm.dart';
import '../models/answers.dart';
import '../models/audit.dart';
import '../models/log.dart';
import '../models/me.dart';
import '../models/status.dart';
import '../time/clock.dart';
import 'abilities.dart';
import 'address.dart';
import 'answer_times.dart';
import 'http_client.dart';
import 'api_result.dart';

/// The key could not be had (Aired's key file is missing, nothing is paired): nothing is
/// sent, and [message] says why in plain words.
class KeyUnavailable implements Exception {
  const KeyUnavailable(this.message);
  final String message;

  @override
  String toString() => 'KeyUnavailable($message)';
}

/// Gives the key for the next request. Read again before each one, because on the station
/// PC it may change after Aired restarts (contract 3.2). Throws [KeyUnavailable] when there
/// is none.
typedef KeySource = Future<String> Function();

final RegExp stationIdPattern = RegExp(r'^[a-z0-9-]{1,32}$');
final RegExp datePattern = RegExp(r'^\d{4}-\d{2}-\d{2}$');

/// Talks to one Aired's control API (contract sections 2 to 4, 6, 9, 11, 13.1, 14).
///
/// It never throws to a screen: every call answers an [ApiResult]. A request that has no
/// answer within [timeout] (10 seconds, contract 10) is **aborted**, not just abandoned,
/// and answered [ApiNoAnswer]; with the platform client's connect timeout (5 s) a request
/// can never reach Aired after its deadline (review C1). The deadline runs on the injected
/// [Scheduler]. Reading routes may be retried freely by their callers; a command is never
/// sent again by this class.
class AiredApiClient {
  AiredApiClient({
    required this.address,
    required this._key,
    http.Client? httpClient,
    this.timeout = const Duration(seconds: 10),
    MonotonicClock? clock,
    Scheduler? scheduler,
    AnswerTimes? answerTimes,
  })  : _http = httpClient ?? createAiredHttpClient(),
        _clock = clock ?? StopwatchClock(),
        _scheduler = scheduler ?? const TimerScheduler(),
        answerTimes = answerTimes ?? AnswerTimes();

  final AiredAddress address;
  final KeySource _key;
  final http.Client _http;
  final MonotonicClock _clock;
  final Scheduler _scheduler;
  final Duration timeout;
  final List<void Function()> _signedOutListeners = [];

  /// Called on every 401, from any request: the station's live connection listens, so
  /// "Signed out: any answer was 401" (contract 8.2) is decided in one place (review I7).
  void addSignedOutListener(void Function() listener) => _signedOutListeners.add(listener);

  void removeSignedOutListener(void Function() listener) =>
      _signedOutListeners.remove(listener);

  /// How long answers take, for the "Slow connection" line (contract 8.6).
  final AnswerTimes answerTimes;

  void close() => _http.close();

  // ---- Reading routes ----

  /// `GET /api/v1/stations`.
  Future<ApiResult<List<String>>> stations() => _get('/api/v1/stations', null, stationsFromJson);

  /// `GET …/status`.
  Future<ApiResult<StationStatus>> status(String station) =>
      _station(station, '/status', null, (b) => StationStatus.fromJson(b));

  /// `GET …/log?date=YYYY-MM-DD`.
  Future<ApiResult<StationLog>> log(String station, String date) => _dated(
        date,
        () => _station(station, '/log', 'date=$date', (b) => StationLog.fromJson(b)),
      );

  /// `GET …/aired[?date=YYYY-MM-DD]`; without a date, the station's current log date.
  Future<ApiResult<AiredDay>> aired(String station, {String? date}) => date == null
      ? _station(station, '/aired', null, (b) => AiredDay.fromJson(b))
      : _dated(
          date,
          () => _station(station, '/aired', 'date=$date', (b) => AiredDay.fromJson(b)),
        );

  /// `GET …/alarms`: the active alarms.
  Future<ApiResult<List<Alarm>>> alarms(String station) =>
      _station(station, '/alarms', null, alarmsFromJson);

  /// `GET …/alarms?history=1`: the last 500 raises and clears, oldest first.
  Future<ApiResult<List<AlarmHistoryEvent>>> alarmHistory(String station) =>
      _station(station, '/alarms', 'history=1', alarmHistoryFromJson);

  /// `GET …/audit`: the last 500 commands received, oldest first.
  Future<ApiResult<List<AuditLine>>> audit(String station) =>
      _station(station, '/audit', null, auditFromJson);

  /// `GET /api/v1/me` (contract 3.6). A 404 here means an Aired older than contract 2.
  Future<ApiResult<Me>> me() => _get('/api/v1/me', null, (b) => Me.fromJson(b));

  /// Finds out what this Aired can do, by the steps of contract section 4. Asked on
  /// connecting, and again after a reconnect whose last answer was a 401 or a 404.
  Future<ApiResult<AiredAbilities>> discover() async {
    final me = await this.me();
    switch (me) {
      case ApiOk(:final value):
        return ApiOk(AiredAbilities(
          generation: AiredGeneration.contract2,
          capabilities: value.capabilities,
          me: value,
        ));
      // 404: an Aired before contract 2. 501 `not_built`: an Aired at APP-R1's stub stage,
      // which has the route but does not carry it out yet; the same, by contract 4's rule
      // that a client keys off what an Aired can do (a contract question: step 2 names 404).
      case ApiRefused(status: 404) || ApiRefused(status: 501, code: 'not_built'):
        break;
      default:
        return _same(me);
    }
    final system = await _get('/api/v1/system', null, (b) => JsonFields.of(b, 'system').raw);
    switch (system) {
      case ApiOk():
        return const ApiOk(AiredAbilities(
          generation: AiredGeneration.plan4,
          capabilities: AiredAbilities.plan4Capabilities,
        ));
      case ApiRefused(status: 404) || ApiRefused(status: 501, code: 'not_built'):
        return const ApiOk(AiredAbilities(
          generation: AiredGeneration.asBuilt,
          capabilities: {},
        ));
      default:
        return _same(system);
    }
  }

  // ---- Commands ----

  /// `POST …/commands` with [body] exactly as given. Used by the command sender, which makes
  /// the body and the request id; nothing here sends anything twice.
  Future<ApiResult<CommandAnswer>> postCommand(String station, Map<String, Object?> body) {
    if (!stationIdPattern.hasMatch(station)) {
      return Future.value(ApiNotSent(Words.notSentBadValue('the station id')));
    }
    return _send(
      'POST',
      '/api/v1/stations/$station/commands',
      null,
      body,
      (b) => CommandAnswer.fromJson(b),
      forCommand: true,
    );
  }

  /// `PUT …/log?date=YYYY-MM-DD` with [body] exactly as given (contract 13.4). Used by the
  /// draft publisher; nothing here sends it twice.
  Future<ApiResult<Map<String, Object?>>> putLog(
    String station,
    String date,
    Map<String, Object?> body,
  ) {
    if (!stationIdPattern.hasMatch(station)) {
      return Future.value(ApiNotSent(Words.notSentBadValue('the station id')));
    }
    return _dated(
      date,
      () => _send(
        'PUT',
        '/api/v1/stations/$station/log',
        'date=$date',
        body,
        (b) => JsonFields.of(b, 'publish answer').raw,
        forCommand: true,
      ),
    );
  }

  // ---- The plumbing ----

  Future<ApiResult<T>> _dated<T>(String date, Future<ApiResult<T>> Function() go) =>
      datePattern.hasMatch(date)
          ? go()
          : Future.value(ApiNotSent(Words.notSentBadValue('the date')));

  Future<ApiResult<T>> _station<T>(
    String station,
    String rest,
    String? query,
    T Function(Object? body) parse,
  ) {
    if (!stationIdPattern.hasMatch(station)) {
      return Future.value(ApiNotSent(Words.notSentBadValue('the station id')));
    }
    return _get('/api/v1/stations/$station$rest', query, parse);
  }

  Future<ApiResult<T>> _get<T>(String path, String? query, T Function(Object? body) parse) =>
      _send('GET', path, query, null, parse, forCommand: false);

  Future<ApiResult<T>> _send<T>(
    String method,
    String path,
    String? query,
    Map<String, Object?>? body,
    T Function(Object? body) parse, {
    required bool forCommand,
  }) async {
    final String key;
    try {
      key = await _key();
    } on KeyUnavailable catch (e) {
      return ApiNotSent(e.message);
    } on Object {
      // The device's secure storage failed (a locked keychain, a damaged keystore).
      return const ApiNotSent(CoreWords.keyUnreadable);
    }
    final String? encoded;
    try {
      encoded = body == null ? null : jsonEncode(body);
    } on Object {
      return ApiNotSent(Words.notSentBadValue('the command'));
    }

    final started = _clock.elapsed;
    // The deadline both ends the wait and aborts the exchange.
    final abort = Completer<void>();
    final cancelDeadline = _scheduler.after(timeout, () {
      if (!abort.isCompleted) abort.complete();
    });
    final http.AbortableRequest request;
    try {
      request = http.AbortableRequest(
        method,
        address.http(path, query),
        abortTrigger: abort.future,
      )
        ..headers['Authorization'] = 'Bearer $key'
        ..headers['Accept'] = 'application/json';
      if (encoded != null) {
        request
          ..headers['Content-Type'] = 'application/json'
          ..body = encoded;
      }
    } on Object {
      cancelDeadline();
      return ApiNotSent(Words.notSentBadValue('the address'));
    }

    final Object outcome;
    try {
      outcome = await Future.any<Object>([
        _http
            .send(request)
            .then(http.Response.fromStream)
            .then<Object>((r) => r, onError: (Object e) => _Failed(e)),
        abort.future.then<Object>((_) => const _TimedOut()),
      ]);
    } finally {
      cancelDeadline();
      // Done with this exchange either way: on a timeout this aborts it; after an answer
      // it changes nothing.
      if (!abort.isCompleted) abort.complete();
    }
    switch (outcome) {
      case _TimedOut():
        return ApiNoAnswer(NoAnswerKind.timedOut, address: address.text, forCommand: forCommand);
      case _Failed(error: http.RequestAbortedException()):
        return ApiNoAnswer(NoAnswerKind.timedOut, address: address.text, forCommand: forCommand);
      case _Failed():
        return ApiNoAnswer(
          NoAnswerKind.connectionFailed,
          address: address.text,
          forCommand: forCommand,
        );
      case final http.Response response:
        answerTimes.record(_clock.elapsed - started);
        final result = _read(response, parse);
        if (result is ApiSignedOut) {
          for (final l in List.of(_signedOutListeners)) {
            l();
          }
        }
        return result;
      default:
        return const ApiUnreadable(0, 'no answer');
    }
  }

  ApiResult<T> _read<T>(http.Response response, T Function(Object? body) parse) {
    final status = response.statusCode;
    Object? json;
    var jsonOk = true;
    try {
      final text = utf8.decode(response.bodyBytes);
      json = text.trim().isEmpty ? null : jsonDecode(text);
    } on FormatException {
      jsonOk = false;
    }

    ErrorBody? errorBody() {
      if (!jsonOk || json == null) return null;
      try {
        return ErrorBody.fromJson(json);
      } on ModelError {
        return null;
      }
    }

    if (status == 200) {
      if (!jsonOk) return ApiUnreadable(status, 'the answer is not JSON');
      try {
        return ApiOk(parse(json));
      } on ModelError catch (e) {
        return ApiUnreadable(status, e.message);
      } on Object {
        // Never throws to a screen, whatever the parser does.
        return ApiUnreadable(status, 'the answer could not be read');
      }
    }
    if (status == 202) {
      try {
        return ApiAsked(CommandAsked.fromJson(json));
      } on ModelError catch (e) {
        return ApiUnreadable(status, e.message);
      } on Object {
        return ApiUnreadable(status, 'the answer could not be read');
      }
    }
    if (status == 401) return ApiSignedOut(errorBody());
    if (status == 500) return ApiFailed(errorBody());
    if (status == 503) return ApiBusy(errorBody());
    if (status >= 400) return ApiRefused(status, errorBody());
    return ApiUnreadable(status, 'HTTP $status is not an answer this route gives');
  }
}

class _TimedOut {
  const _TimedOut();
}

class _Failed {
  const _Failed(this.error);
  final Object error;
}

/// The same outcome, carried to a result of another type (it holds no value).
ApiResult<T> _same<T>(ApiResult<Object?> r) => switch (r) {
      ApiOk() => ApiUnreadable<T>(200, 'unexpected'),
      ApiAsked(:final asked) => ApiAsked<T>(asked),
      ApiRefused(:final status, :final body) => ApiRefused<T>(status, body),
      ApiBusy(:final body) => ApiBusy<T>(body),
      ApiFailed(:final body) => ApiFailed<T>(body),
      ApiSignedOut(:final body) => ApiSignedOut<T>(body),
      ApiNoAnswer(:final kind, :final address, :final forCommand) =>
        ApiNoAnswer<T>(kind, address: address, forCommand: forCommand),
      ApiUnreadable(:final status, :final problem) => ApiUnreadable<T>(status, problem),
      ApiNotSent(:final message) => ApiNotSent<T>(message),
    };
