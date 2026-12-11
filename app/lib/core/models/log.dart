import '../json/json_fields.dart';
import '../time/station_time.dart';

/// `GET …/log?date=` (contract 13.1), with the editor's fields of 13.2 when the Aired sends
/// them (capability `log_edit`).
class StationLog {
  const StationLog({
    required this.date,
    required this.version,
    required this.fromBlock,
    required this.items,
    required this.fill,
    this.onAir,
    this.newestVersion,
    this.sideItems = const [],
  });

  factory StationLog.fromJson(Object? json, [String path = 'log']) {
    final f = JsonFields.of(json, path);
    final onAir = f.objOrNull('on_air');
    return StationLog(
      date: f.date('date'),
      version: f.integer('version'),
      fromBlock: f.integer('from_block'),
      items: f.list('items', LogItem.fromJson),
      fill: f.list('fill', LogFill.fromJson),
      onAir: onAir == null
          ? null
          : OnAirPart(
              from: onAir.time('from'),
              to: onAir.time('to'),
              itemIds: onAir.list('item_ids', readString),
            ),
      newestVersion: f.intOrNull('newest_version'),
      sideItems: f.listOrEmpty('side_items', (v, p) => JsonFields.of(v, p).raw),
    );
  }

  final String date;
  final int version;
  final int fromBlock;
  final List<LogItem> items;
  final List<LogFill> fill;

  /// The part of the log on air now (13.2); null when none or not sent.
  final OnAirPart? onAir;
  final int? newestVersion;

  /// Side items (LIVE, 13.2), exactly as they came: an editor must carry every one through,
  /// unknown fields included, when it publishes.
  final List<Map<String, Object?>> sideItems;
}

class LogItem {
  const LogItem({
    required this.itemId,
    required this.kind,
    required this.title,
    required this.artist,
    required this.time,
    required this.timing,
    required this.plannedStart,
    required this.plannedEnd,
    required this.outcome,
    required this.dropped,
    this.audio,
    this.segue,
    this.droppable,
    this.hour,
    this.breakId,
    this.command,
    this.seconds,
  });

  factory LogItem.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return LogItem(
      itemId: f.str('item_id'),
      kind: f.str('kind'),
      title: f.strOrNull('title'),
      artist: f.strOrNull('artist'),
      time: f.time('time'),
      timing: f.str('timing'),
      plannedStart: f.timeOrNull('planned_start'),
      plannedEnd: f.timeOrNull('planned_end'),
      outcome: f.strOrNull('outcome'),
      dropped: f.strOrNull('dropped'),
      audio: f.strOrNull('audio'),
      segue: f.strOrNull('segue'),
      droppable: f.boolOrNull('droppable'),
      hour: f.intOrNull('hour'),
      breakId: f.strOrNull('break_id'),
      command: f.strOrNull('command'),
      seconds: f.numberOrNull('seconds'),
    );
  }

  final String itemId;
  final String kind;
  final String? title;
  final String? artist;

  /// The start the log wrote, in the station's offset.
  final StationTime time;

  /// `hard`, `soft` or `none`.
  final String timing;
  final StationTime? plannedStart;
  final StationTime? plannedEnd;

  /// `as_scheduled`, `cut`, `stand_in`, or null when not placed.
  final String? outcome;

  /// Null, or why it will not play.
  final String? dropped;

  // 13.2, the editor's fields (null on an Aired without `log_edit`).
  final String? audio;
  final String? segue;
  final bool? droppable;
  final int? hour;
  final String? breakId;
  final String? command;
  final double? seconds;
}

class LogFill {
  const LogFill({required this.itemId, required this.plannedStart, required this.plannedEnd});

  factory LogFill.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return LogFill(
      itemId: f.str('item_id'),
      plannedStart: f.time('planned_start'),
      plannedEnd: f.time('planned_end'),
    );
  }

  final String itemId;
  final StationTime plannedStart;
  final StationTime plannedEnd;
}

class OnAirPart {
  const OnAirPart({required this.from, required this.to, required this.itemIds});
  final StationTime from;
  final StationTime to;
  final List<String> itemIds;
}
