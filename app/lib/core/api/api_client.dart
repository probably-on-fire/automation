import 'dart:async';
import 'dart:convert';

import 'package:http/http.dart' as http;

import '../../words/words.dart';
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
/// answer within [timeout] (10 seconds, contract 10) is given up as [ApiNoAnswer]. Reading
/// routes may be retried freely by their callers; a command is never sent again by this
/// class.
class AiredApiClient {
  AiredApiClient({
    required this.address,
    required this._key,
    http.Client? httpClient,
    this.timeout = const Duration(seconds: 10),
    MonotonicClock? clock,
    AnswerTimes? answerTimes,
  })  : _http = httpClient ?? http.Client(),
        _clock = clock ?? StopwatchClock(),
        answerTimes = answerTimes ?? AnswerTimes();

  final AiredAddress address;
  final KeySource _key;
  final http.Client _http;
  final MonotonicClock _clock;
  final Duration timeout;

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
      case ApiRefused(status: 404):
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
      case ApiRefused(status: 404):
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
    }
    final started = _clock.elapsed;
    final http.Response response;
    try {
      final request = http.Request(method, address.http(path, query))
        ..headers['Authorization'] = 'Bearer $key'
        ..headers['Accept'] = 'application/json';
      if (body != null) {
        request
          ..headers['Content-Type'] = 'application/json'
          ..body = jsonEncode(body);
      }
      // One deadline for the whole exchange: sending, the headers and the body.
      response = await _http.send(request).then(http.Response.fromStream).timeout(timeout);
    } on TimeoutException {
      return ApiNoAnswer(NoAnswerKind.timedOut, address: address.text, forCommand: forCommand);
    } on Exception {
      return ApiNoAnswer(
        NoAnswerKind.connectionFailed,
        address: address.text,
        forCommand: forCommand,
      );
    }
    answerTimes.record(_clock.elapsed - started);
    return _read(response, parse);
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
      }
    }
    if (status == 202) {
      try {
        return ApiAsked(CommandAsked.fromJson(json));
      } on ModelError catch (e) {
        return ApiUnreadable(status, e.message);
      }
    }
    if (status == 401) return ApiSignedOut(errorBody());
    if (status == 500) return ApiFailed(errorBody());
    if (status == 503) return ApiBusy(errorBody());
    if (status >= 400) return ApiRefused(status, errorBody());
    return ApiUnreadable(status, 'HTTP $status is not an answer this route gives');
  }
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
