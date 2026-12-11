import '../json/json_fields.dart';
import '../time/station_time.dart';

/// One line of `GET …/audit` (contract 14): a command Aired received.
class AuditLine {
  const AuditLine({
    required this.time,
    required this.station,
    required this.who,
    required this.source,
    required this.command,
    required this.args,
    required this.reason,
    required this.requestId,
    required this.result,
    this.fromBlock,
    this.detail,
    this.error,
    this.code,
    this.principal,
    this.confirmedBy,
  });

  factory AuditLine.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return AuditLine(
      time: f.time('time'),
      station: f.str('station'),
      who: f.str('who'),
      source: f.str('source'),
      command: f.strOrNull('command'),
      args: f.objOrNull('args')?.raw ?? const {},
      reason: f.str('reason'),
      requestId: f.strOrNull('request_id'),
      result: f.str('result'),
      fromBlock: f.intOrNull('from_block'),
      detail: f.strOrNull('detail'),
      error: f.strOrNull('error'),
      code: f.strOrNull('code'),
      principal: f.strOrNull('principal'),
      confirmedBy: f.strOrNull('confirmed_by'),
    );
  }

  final StationTime time;
  final String station;
  final String who;

  /// `page`, `api`, `cli`, `mcp`, `app`, `phone`, `closure`; another word as it is.
  final String source;

  /// Null when the body was not a command.
  final String? command;
  final Map<String, Object?> args;
  final String reason;
  final String? requestId;

  /// `done`, `duplicate`, `refused`, `expired`; Plan 4 adds `asked`, `declined`,
  /// `unanswered`, `withdrawn`, `taken`.
  final String result;
  final int? fromBlock;
  final String? detail;
  final String? error;
  final String? code;
  final String? principal;
  final String? confirmedBy;
}

/// `GET …/audit`: `{"audit": [...]}`, oldest first.
List<AuditLine> auditFromJson(Object? json) =>
    JsonFields.of(json, 'audit answer').list('audit', AuditLine.fromJson);
