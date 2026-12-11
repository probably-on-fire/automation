import '../json/json_fields.dart';
import '../time/station_time.dart';
import 'alarm.dart';

/// One station's status (contract section 6): the answer of `GET …/status` and every live
/// status message (section 7), full or short (7.1).
///
/// A live status message sent before Aired's first status has `time` null and only
/// `station`, `age_ms` (null) and `alarms` ([isStarting]).
///
/// Fields of 6.1 that a short message keeps must be present (a status without `stopped` is a
/// broken answer, not an older Aired); the ones a short message drops, and everything added
/// later, may be missing and then read as "this Aired does not have it" (contract section 4).
class StationStatus {
  const StationStatus({
    required this.station,
    required this.time,
    required this.ageMs,
    required this.stopped,
    required this.now,
    required this.next,
    required this.nextHard,
    required this.outputs,
    required this.fallbackReady,
    required this.alarms,
    this.playheadBlock,
    this.engines = const [],
    this.diskFreeBytes,
    this.assistantOnAirField,
    this.waiting = const [],
    this.summary,
    this.name,
    this.localTime,
    this.logDate,
    this.logVersion,
    this.short = false,
    this.live,
    this.streams = const [],
  });

  factory StationStatus.fromJson(Object? json, [String path = 'status']) {
    final f = JsonFields.of(json, path);
    final station = f.str('station');
    if (!f.has('time')) throw ModelError(f.at('time'), 'missing');
    final time = f.timeOrNull('time');
    final alarms = f.list('alarms', Alarm.fromJson);
    if (time == null) {
      // Aired has no status yet (contract 7: ws.status.starting).
      return StationStatus(
        station: station,
        time: null,
        ageMs: _age(f, required: false),
        stopped: false,
        now: null,
        next: const [],
        nextHard: null,
        outputs: const [],
        fallbackReady: false,
        alarms: alarms,
        name: f.strOrNull('name'),
      );
    }
    for (final k in const ['now', 'next_hard']) {
      if (!f.has(k)) throw ModelError(f.at(k), 'missing');
    }
    final nextHard = f.objOrNull('next_hard');
    final live = f.objOrNull('live');
    return StationStatus(
      station: station,
      time: time,
      ageMs: _age(f, required: true),
      stopped: f.boolean('stopped'),
      now: f.objOrNull('now') == null ? null : StatusItem.fromJson(f.raw['now'], f.at('now')),
      next: f.list('next', StatusItem.fromJson),
      nextHard: nextHard == null
          ? null
          : NextHard(time: nextHard.time('time'), inMs: nextHard.integer('in_ms')),
      outputs: f.list('outputs', OutputState.fromJson),
      fallbackReady: f.boolean('fallback_ready'),
      alarms: alarms,
      playheadBlock: f.intOrNull('playhead_block'),
      engines: f.listOrEmpty('engines', EngineState.fromJson),
      diskFreeBytes: f.intOrNull('disk_free_bytes'),
      assistantOnAirField: f.boolOrNull('assistant_on_air'),
      waiting: f.listOrEmpty('waiting', WaitingRequest.fromJson),
      summary: f.objOrNull('summary') == null
          ? null
          : Summary.fromJson(f.raw['summary'], f.at('summary')),
      name: f.strOrNull('name'),
      localTime: f.timeOrNull('local_time'),
      logDate: f.dateOrNull('log_date'),
      logVersion: f.intOrNull('log_version'),
      short: f.boolOrNull('short') ?? false,
      live: live == null ? null : LiveStatus.fromJson(live),
      streams: f.listOrEmpty('streams', StreamState.fromJson),
    );
  }

  /// The most `age_ms` can sensibly be: a day. Anything larger, and anything negative (the
  /// contract: "never negative"), is refused, so the live status treats the message as
  /// unreadable and the screen as not live, instead of stretching the live window.
  static const int maxAgeMs = 24 * 60 * 60 * 1000;

  static int? _age(JsonFields f, {required bool required}) {
    final age = required ? f.integer('age_ms') : f.intOrNull('age_ms');
    if (age != null && (age < 0 || age > maxAgeMs)) {
      throw ModelError(f.at('age_ms'), 'must be 0 to $maxAgeMs, got $age');
    }
    return age;
  }

  final String station;

  /// When Aired made this status; null before its first one ([isStarting]).
  final StationTime? time;

  /// How old the status was when Aired sent it; null only before the first status.
  final int? ageMs;
  final bool stopped;

  /// The item of the log at this moment. On air only if the headline rule (6.2) says so.
  final StatusItem? now;
  final List<StatusItem> next;
  final NextHard? nextHard;

  /// The main output first.
  final List<OutputState> outputs;
  final bool fallbackReady;
  final List<Alarm> alarms;

  /// Missing from a short message.
  final int? playheadBlock;
  final List<EngineState> engines;
  final int? diskFreeBytes;

  // Plan 4 (6.3).
  final bool? assistantOnAirField;
  final List<WaitingRequest> waiting;
  final Summary? summary;

  // The app's (6.4).
  final String? name;
  final StationTime? localTime;
  final String? logDate;
  final int? logVersion;
  final bool short;

  // Project 6 (6.5). Null and empty on an Aired without it.
  final LiveStatus? live;
  final List<StreamState> streams;

  /// A live status message sent before Aired's first status.
  bool get isStarting => time == null;

  /// `assistant_on_air`; false when this Aired does not send it.
  bool get assistantOnAir => assistantOnAirField ?? false;

  /// The station's name as people write it, else its id (6.4).
  String get displayName => name ?? station;

  OutputState? get mainOutput => outputs.isEmpty ? null : outputs.first;
}

/// An item in `now` and `next` (6.1).
class StatusItem {
  const StatusItem({
    required this.itemId,
    required this.logDate,
    required this.kind,
    required this.title,
    required this.artist,
    required this.started,
    required this.ends,
    required this.progressMs,
  });

  factory StatusItem.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return StatusItem(
      itemId: f.str('item_id'),
      logDate: f.date('log_date'),
      kind: f.str('kind'),
      title: f.strOrNull('title'),
      artist: f.strOrNull('artist'),
      started: f.time('started'),
      ends: f.time('ends'),
      progressMs: f.integer('progress_ms'),
    );
  }

  final String itemId;
  final String logDate;

  /// A log kind, `fill`, or `unknown`; another word is shown as it is.
  final String kind;
  final String? title;
  final String? artist;
  final StationTime started;
  final StationTime ends;
  final int progressMs;

  /// Whether [other] names the same item of the same day's log.
  bool sameItemAs(StatusItem? other) =>
      other != null && other.itemId == itemId && other.logDate == logDate;
}

class NextHard {
  const NextHard({required this.time, required this.inMs});
  final StationTime time;
  final int inMs;
}

/// One sound output (6.1); `device`, `offset_ms`, `ppm` are missing from a short message.
class OutputState {
  const OutputState({
    required this.name,
    required this.running,
    required this.playing,
    required this.source,
    required this.peakL,
    required this.peakR,
    this.device,
    this.offsetMs,
    this.ppm,
    this.liveClassField,
  });

  factory OutputState.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    if (!f.has('source')) throw ModelError(f.at('source'), 'missing');
    return OutputState(
      name: f.str('name'),
      running: f.boolean('running'),
      playing: f.boolean('playing'),
      source: f.strOrNull('source'),
      peakL: f.numberOrNull('peak_l'),
      peakR: f.numberOrNull('peak_r'),
      device: f.strOrNull('device'),
      offsetMs: f.numberOrNull('offset_ms'),
      ppm: f.numberOrNull('ppm'),
      liveClassField: f.strOrNull('live_class'),
    );
  }

  final String name;
  final bool running;
  final bool playing;

  /// `a`, `b`, `fallback`, `silence`, or null before any.
  final String? source;

  /// dBFS, or null when not known.
  final double? peakL;
  final double? peakR;
  final String? device;
  final double? offsetMs;
  final double? ppm;
  final String? liveClassField;

  /// `none`, `over`, `cover` or `priority` (LIVE); `none` when not sent.
  String get liveClass => liveClassField ?? 'none';
}

class EngineState {
  const EngineState({
    required this.role,
    required this.running,
    required this.pid,
    required this.restarts,
  });

  factory EngineState.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return EngineState(
      role: f.str('role'),
      running: f.boolean('running'),
      pid: f.intOrNull('pid'),
      restarts: f.integer('restarts'),
    );
  }

  final String role;
  final bool running;
  final int? pid;
  final int restarts;
}

/// The one summary sentence (6.3, Plan 4 E2).
class Summary {
  const Summary({required this.colour, required this.text});

  factory Summary.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return Summary(colour: f.str('colour'), text: f.str('text'));
  }

  /// `green`, `amber` or `red`.
  final String colour;
  final String text;
}

/// An assistant's request waiting for a person (6.3, Plan 4 A2; section 12).
class WaitingRequest {
  const WaitingRequest({
    required this.id,
    required this.command,
    required this.sentence,
    required this.expiresAt,
    this.itemId,
    this.logDate,
    this.reason,
    this.askedBy,
    this.askedAt,
  });

  factory WaitingRequest.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return WaitingRequest(
      id: f.str('id'),
      command: f.str('command'),
      sentence: f.str('sentence'),
      expiresAt: f.time('expires_at'),
      itemId: f.strOrNull('item_id'),
      logDate: f.dateOrNull('log_date'),
      reason: f.strOrNull('reason'),
      askedBy: f.strOrNull('asked_by'),
      askedAt: f.timeOrNull('asked_at'),
    );
  }

  final String id;
  final String command;
  final String sentence;
  final StationTime expiresAt;
  final String? itemId;
  final String? logDate;
  final String? reason;
  final String? askedBy;
  final StationTime? askedAt;
}

/// Project 6's `live` (6.5): only what a board needs for its LIVE headline (6.2 row 4a).
/// Defined in `docs/live/control-api-live.md` section 6; the rest is ignored here.
class LiveStatus {
  const LiveStatus({required this.running, required this.sources});

  factory LiveStatus.fromJson(JsonFields f) => LiveStatus(
        running: f.boolean('running'),
        sources: f.listOrEmpty('sources', LiveSource.fromJson),
      );

  final bool running;
  final List<LiveSource> sources;
}

class LiveSource {
  const LiveSource({
    required this.source,
    required this.name,
    required this.type,
    required this.state,
    this.since,
    this.until,
  });

  factory LiveSource.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return LiveSource(
      source: f.str('source'),
      name: f.str('name'),
      type: f.str('type'),
      state: f.str('state'),
      since: f.timeOrNull('since'),
      until: f.timeOrNull('until'),
    );
  }

  final String source;
  final String name;

  /// `phone` or `card`.
  final String type;

  /// `offline`, `connected`, `standby`, `on_air`, `in_break`, `stalled`.
  final String state;
  final StationTime? since;
  final StationTime? until;
}

class StreamState {
  const StreamState({required this.name, required this.connected, this.title});

  factory StreamState.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return StreamState(
      name: f.str('name'),
      title: f.strOrNull('title'),
      connected: f.boolean('connected'),
    );
  }

  final String name;
  final String? title;
  final bool connected;
}
