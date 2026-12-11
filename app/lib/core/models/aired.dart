import '../json/json_fields.dart';
import '../time/station_time.dart';

/// `GET …/aired?date=` (contract 14): what went to air for one log date, oldest first.
class AiredDay {
  const AiredDay({required this.date, required this.rows});

  /// Rows that are neither an item, a gap nor (LIVE) a live row are skipped, as the
  /// contract asks of a client.
  factory AiredDay.fromJson(Object? json, [String path = 'aired']) {
    final f = JsonFields.of(json, path);
    final rows = <AiredRow>[];
    final list = f.list('rows', (v, p) => (v, p));
    for (final (value, rowPath) in list) {
      final row = AiredRow.fromJson(value, rowPath);
      if (row != null) rows.add(row);
    }
    return AiredDay(date: f.date('date'), rows: rows);
  }

  final String date;
  final List<AiredRow> rows;
}

sealed class AiredRow {
  const AiredRow();

  /// Null for a row this app does not know how to show (neither `item_id` nor `gap`, and
  /// not a live row).
  static AiredRow? fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    if (f.has('gap')) return AiredGap.fromJson(f);
    if (f.has('item_id')) return AiredItemRow.fromJson(f);
    if (f.strOrNull('kind') == 'live') return AiredLiveRow.fromJson(f);
    return null;
  }
}

/// A part of the day with no record: shown as a gap, in words, never hidden.
class AiredGap extends AiredRow {
  const AiredGap({
    required this.fromBlock,
    required this.toBlock,
    required this.reason,
    required this.clockMovedBack,
  });

  factory AiredGap.fromJson(JsonFields f) {
    if (!f.boolean('gap')) throw ModelError(f.at('gap'), 'a gap row must say "gap": true');
    return AiredGap(
      fromBlock: f.integer('from_block'),
      toBlock: f.integer('to_block'),
      reason: f.str('reason'),
      clockMovedBack: f.boolOrNull('clock_moved_back') ?? false,
    );
  }

  final int fromBlock;
  final int toBlock;
  final String reason;
  final bool clockMovedBack;
}

/// One item of the log, as it went to air.
class AiredItemRow extends AiredRow {
  const AiredItemRow({
    required this.itemId,
    required this.logDate,
    required this.path,
    required this.start,
    required this.end,
    required this.startBlock,
    required this.endBlock,
    required this.playedAs,
    required this.ended,
    required this.onAirMs,
    required this.aired,
    required this.faults,
    this.kind,
    this.title,
    this.artist,
    this.forItem,
  });

  factory AiredItemRow.fromJson(JsonFields f) => AiredItemRow(
        itemId: f.str('item_id'),
        logDate: f.date('log_date'),
        kind: f.strOrNull('kind'),
        title: f.strOrNull('title'),
        artist: f.strOrNull('artist'),
        path: f.str('path'),
        start: f.time('start'),
        end: f.time('end'),
        startBlock: f.integer('start_block'),
        endBlock: f.integer('end_block'),
        playedAs: f.str('played_as'),
        forItem: f.strOrNull('for_item'),
        ended: f.str('ended'),
        onAirMs: f.integer('on_air_ms'),
        aired: f.boolean('aired'),
        faults: f.list('faults', readString),
      );

  final String itemId;
  final String logDate;

  /// Not present on fill and stand-in rows.
  final String? kind;
  final String? title;
  final String? artist;
  final String path;
  final StationTime start;
  final StationTime end;
  final int startBlock;
  final int endBlock;

  /// `scheduled`, `fill` or `stand_in`.
  final String playedAs;
  final String? forItem;

  /// `complete`, `cut`, `skipped`, `dropped`, `not_aired`, (LIVE) `covered`; another word is
  /// shown as it is.
  final String ended;
  final int onAirMs;

  /// False: DID NOT AIR, whatever [ended] says.
  final bool aired;
  final List<String> faults;
}

/// LIVE: a time a live source was on air (contract 14; `docs/live/control-api-live.md` 7).
class AiredLiveRow extends AiredRow {
  const AiredLiveRow({
    required this.source,
    required this.start,
    required this.end,
    required this.onAirMs,
    required this.ended,
    required this.faults,
    this.title,
    this.logItem,
    this.logDate,
    this.mode,
    this.by,
  });

  factory AiredLiveRow.fromJson(JsonFields f) => AiredLiveRow(
        source: f.str('source'),
        title: f.strOrNull('title'),
        logItem: f.strOrNull('log_item'),
        logDate: f.dateOrNull('log_date'),
        mode: f.strOrNull('mode'),
        start: f.time('start'),
        end: f.time('end'),
        onAirMs: f.integer('on_air_ms'),
        ended: f.str('ended'),
        faults: f.listOrEmpty('faults', readString),
        by: f.strOrNull('by'),
      );

  final String source;
  final String? title;
  final String? logItem;
  final String? logDate;
  final String? mode;
  final StationTime start;
  final StationTime end;
  final int onAirMs;
  final String ended;
  final List<String> faults;
  final String? by;
}
