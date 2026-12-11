import '../json/json_fields.dart';
import '../time/station_time.dart';

/// 200 to `POST …/commands` (contract 9.1). Extra fields are accepted.
class CommandAnswer {
  const CommandAnswer({
    required this.fromBlock,
    required this.heardAt,
    required this.detail,
    required this.duplicate,
    required this.unchanged,
    required this.date,
  });

  factory CommandAnswer.fromJson(Object? json, [String path = 'command answer']) {
    final f = JsonFields.of(json, path);
    return CommandAnswer(
      fromBlock: f.integer('from_block'),
      heardAt: f.time('heard_at'),
      detail: f.str('detail'),
      duplicate: f.boolean('duplicate'),
      unchanged: f.boolOrNull('unchanged') ?? false,
      date: f.dateOrNull('date'),
    );
  }

  final int fromBlock;

  /// When the change is heard (UTC).
  final StationTime heardAt;

  /// What was done, in plain words; show it whole.
  final String detail;

  /// This request id had been answered before: nothing was done a second time.
  final bool duplicate;
  final bool unchanged;

  /// The log date a `reload_log` loaded; null for other commands.
  final String? date;
}

/// 202 to `POST …/commands`: nothing done yet, a person is being asked (Plan 4: an
/// assistant's command; LIVE: a phone asking the studio).
class CommandAsked {
  const CommandAsked({required this.say, this.expiresAt, this.waitingId, this.code});

  factory CommandAsked.fromJson(Object? json, [String path = 'command answer']) {
    final f = JsonFields.of(json, path);
    return CommandAsked(
      say: f.str('say'),
      expiresAt: f.timeOrNull('expires_at'),
      waitingId: f.strOrNull('waiting_id'),
      code: f.strOrNull('code'),
    );
  }

  /// Aired's sentence.
  final String say;
  final StationTime? expiresAt;
  final String? waitingId;
  final String? code;
}

/// Every error answer: `{"error": "<plain words>"}`, maybe with `code` and more (2.3).
class ErrorBody {
  const ErrorBody({required this.error, this.code, this.needs, this.extra = const {}});

  factory ErrorBody.fromJson(Object? json, [String path = 'error answer']) {
    final f = JsonFields.of(json, path);
    return ErrorBody(
      error: f.str('error'),
      code: f.strOrNull('code'),
      needs: f.strOrNull('needs'),
      extra: f.raw,
    );
  }

  /// To be shown to a person exactly as it is.
  final String error;

  /// A short fixed word a program may test (Plan 4 and later); never decide from [error].
  final String? code;

  /// The right a screen lacked (`not_allowed`).
  final String? needs;

  /// The whole answer, for fields a later track reads (`tries_left`, `current`, …).
  final Map<String, Object?> extra;
}

/// `GET /api/v1/stations`: `{"stations": [...]}`.
List<String> stationsFromJson(Object? json) =>
    JsonFields.of(json, 'stations answer').list('stations', readString);
