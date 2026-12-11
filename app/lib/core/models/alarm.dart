import '../json/json_fields.dart';
import '../time/station_time.dart';

/// How bad an alarm is. An unknown word is shown as WARNING (contract 11.1, call 19).
enum AlarmSeverity { critical, warning, info }

/// One active alarm (contract 11.1): `GET …/alarms`, the status, every live status message.
class Alarm {
  const Alarm({
    required this.key,
    required this.severityWord,
    required this.text,
    required this.raised,
    required this.count,
    this.happened,
    this.doing,
    this.todo,
    this.needsPersonField,
    this.seen,
  });

  factory Alarm.fromJson(Object? json, [String path = 'alarm']) {
    final f = JsonFields.of(json, path);
    final seen = f.objOrNull('seen');
    return Alarm(
      key: f.str('key'),
      severityWord: f.str('severity'),
      text: f.str('text'),
      raised: f.time('raised'),
      count: f.integer('count'),
      happened: f.strOrNull('happened'),
      doing: f.strOrNull('doing'),
      todo: f.strOrNull('todo'),
      needsPersonField: f.boolOrNull('needs_person'),
      seen: seen == null ? null : AlarmSeen(by: seen.str('by'), at: seen.time('at')),
    );
  }

  /// Stable: a stem, or stem `:` suffix (`output-down:main`).
  final String key;

  /// The word as Aired sent it.
  final String severityWord;

  /// One line for staff; with Plan 4, the three parts joined.
  final String text;
  final StationTime raised;
  final int count;

  /// The three parts (Plan 4). All null for an alarm raised the old way.
  final String? happened;
  final String? doing;
  final String? todo;

  /// `needs_person` as sent; null when this Aired does not send it.
  final bool? needsPersonField;
  final AlarmSeen? seen;

  /// The stem of [key]: `output-down` for `output-down:main`.
  String get stem {
    final i = key.indexOf(':');
    return i < 0 ? key : key.substring(0, i);
  }

  AlarmSeverity get severity => switch (severityWord) {
        'critical' => AlarmSeverity.critical,
        'info' => AlarmSeverity.info,
        _ => AlarmSeverity.warning,
      };

  /// Whether the three parts were sent (else a screen shows [text] under WHAT HAPPENED).
  bool get hasParts => happened != null;

  /// Whether a person must act (contract 11.1): `needs_person` when sent; when missing, true
  /// when `todo` is present and does not begin "You do not need to do anything.".
  bool get needsPerson {
    final sent = needsPersonField;
    if (sent != null) return sent;
    final t = todo;
    return t != null && !t.startsWith('You do not need to do anything.');
  }
}

class AlarmSeen {
  const AlarmSeen({required this.by, required this.at});
  final String by;
  final StationTime at;
}

/// `GET …/alarms`: `{"alarms": [...]}`.
List<Alarm> alarmsFromJson(Object? json) {
  final f = JsonFields.of(json, 'alarms answer');
  return f.list('alarms', Alarm.fromJson);
}

/// One line of `GET …/alarms?history=1`: a raise or a clear.
class AlarmHistoryEvent {
  const AlarmHistoryEvent({
    required this.time,
    required this.event,
    required this.key,
    required this.station,
    this.severityWord,
    this.text,
    this.count,
    this.reason,
  });

  factory AlarmHistoryEvent.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return AlarmHistoryEvent(
      time: f.time('time'),
      event: f.str('event'),
      key: f.str('key'),
      station: f.str('station'),
      severityWord: f.strOrNull('severity'),
      text: f.strOrNull('text'),
      count: f.intOrNull('count'),
      reason: f.strOrNull('reason'),
    );
  }

  final StationTime time;

  /// `raised` or `cleared`; another word is shown as it is.
  final String event;
  final String key;
  final String station;
  final String? severityWord;
  final String? text;
  final int? count;
  final String? reason;
}

/// `GET …/alarms?history=1`: `{"history": [...]}`, oldest first.
List<AlarmHistoryEvent> alarmHistoryFromJson(Object? json) {
  final f = JsonFields.of(json, 'alarm history');
  return f.list('history', AlarmHistoryEvent.fromJson);
}
