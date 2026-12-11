import '../../core/models/alarm.dart';
import '../../core/models/status.dart';
import '../../words/words.dart';
import 'board_words.dart';

/// Which row of the contract's headline table (6.2) a status falls in.
enum HeadlineKind {
  starting,
  notRunning,
  noDevice,
  stopped,
  live,
  fallback,
  silence,
  onAir,
  onAirNothing,
}

/// The big word on the board and the line under it: what is really reaching the main sound
/// output (contract 6.2). Worked out here and nowhere else in these screens.
class Headline {
  const Headline._(this.kind, this.word, this.line, {this.item, this.logAt});

  /// The first row of the contract's table that fits wins.
  factory Headline.of(StationStatus status) {
    final now = status.now;
    final at = now == null ? null : BoardWords.logIsAt(itemTitle(now));
    if (status.isStarting) {
      return const Headline._(
        HeadlineKind.starting,
        BoardWords.headStarting,
        BoardWords.lineStarting,
      );
    }
    final main = status.mainOutput;
    if (main == null || !main.running) {
      return Headline._(
        HeadlineKind.notRunning,
        BoardWords.headNotPlaying,
        BoardWords.lineNotRunning,
        logAt: at,
      );
    }
    if (!main.playing) {
      return Headline._(
        HeadlineKind.noDevice,
        BoardWords.headNotPlaying,
        BoardWords.lineNoDevice,
        logAt: at,
      );
    }
    if (status.stopped) {
      return Headline._(
        HeadlineKind.stopped,
        BoardWords.headStopped,
        BoardWords.lineStopped,
        logAt: at,
      );
    }
    if (main.liveClassField != null &&
        (main.liveClass == 'cover' || main.liveClass == 'priority')) { // not shown
      String? name;
      for (final source in status.live?.sources ?? const <LiveSource>[]) {
        if (source.state == 'on_air') { // not shown
          name = source.name;
          break;
        }
      }
      return Headline._(
        HeadlineKind.live,
        BoardWords.headLive,
        name == null ? BoardWords.lineLiveUnnamed : BoardWords.lineLive(name),
        logAt: at,
      );
    }
    if (main.source == 'fallback') { // not shown
      return Headline._(
        HeadlineKind.fallback,
        BoardWords.headFallback,
        BoardWords.lineFallback,
        logAt: at,
      );
    }
    if (main.source == 'silence') { // not shown
      return Headline._(
        HeadlineKind.silence,
        BoardWords.headSilence,
        BoardWords.lineSilence,
        logAt: at,
      );
    }
    if (now != null) {
      return Headline._(
        HeadlineKind.onAir,
        BoardWords.headOnAir,
        itemTitle(now),
        item: now,
      );
    }
    return const Headline._(
      HeadlineKind.onAirNothing,
      BoardWords.headOnAir,
      BoardWords.lineNothing,
    );
  }

  final HeadlineKind kind;

  /// `ON AIR`, `FALLBACK`, `STOPPED`, …
  final String word;

  /// The line under it; for [HeadlineKind.onAir] the item's title.
  final String line;

  /// The item on air: set only for row 7. **Skip and Play now act on `now` only then**
  /// (contract 6.2); in every other row there is no progress bar either.
  final StatusItem? item;

  /// "The log is at: (title)", for the rows where the log's item is not what is heard.
  final String? logAt;

  /// The station's programme (or a live source) is what is heard.
  bool get programmeOnAir =>
      kind == HeadlineKind.onAir || kind == HeadlineKind.onAirNothing || kind == HeadlineKind.live;
}

/// An item's name as a person reads it.
String itemTitle(StatusItem item) {
  if (item.kind == 'fill') return BoardWords.fill; // not shown
  return item.title ?? item.itemId;
}

/// The artist to show beside a title; none for fill.
String? itemArtist(StatusItem item) {
  if (item.kind == 'fill') return null; // not shown
  final a = item.artist;
  return a == null || a.isEmpty ? null : a;
}

/// The one summary sentence (contract 11.1): Aired's own `summary` when it sends one;
/// otherwise the same sentence made by Plan 4's rule.
Summary summaryOf(StationStatus status, Headline headline) {
  final sent = status.summary;
  if (sent != null) return sent;
  if (!headline.programmeOnAir) {
    return Summary(colour: 'red', text: BoardWords.summaryOffAir(headline.line)); // not shown
  }
  final n = status.alarms.length;
  if (n == 0) return const Summary(colour: 'green', text: BoardWords.summaryNormal); // not shown
  return Summary(colour: 'amber', text: BoardWords.summaryAttention(n)); // not shown
}

int _rank(Alarm a) => switch (a.severity) {
      AlarmSeverity.critical => 0,
      AlarmSeverity.warning => 1,
      AlarmSeverity.info => 2,
    };

/// The alarms, worst first; among equals the oldest first.
List<Alarm> worstFirst(List<Alarm> alarms) {
  final sorted = List<Alarm>.of(alarms);
  sorted.sort((a, b) {
    final byLevel = _rank(a).compareTo(_rank(b));
    return byLevel != 0 ? byLevel : a.raised.compareTo(b.raised);
  });
  return sorted;
}

/// The worst alarm that needs a person: its `todo` is shown under the summary sentence
/// (contract 11.1). Null when none does, or the one that does has no `todo`.
Alarm? worstNeedingPerson(List<Alarm> alarms) {
  for (final a in worstFirst(alarms)) {
    if (a.needsPerson && a.todo != null) return a;
  }
  return null;
}

/// The urgent alarm whose headline goes in the red band: the oldest urgent one.
Alarm? bandAlarm(List<Alarm> alarms) {
  for (final a in worstFirst(alarms)) {
    if (a.severity == AlarmSeverity.critical) return a;
  }
  return null;
}

/// The words on the alarm button: a count and the worst level in words (`1 alarm`,
/// `URGENT: 2`). Null when there are no alarms (the button is hidden).
String? alarmButtonLabel(List<Alarm> alarms) {
  if (alarms.isEmpty) return null;
  final urgent = alarms.where((a) => a.severity == AlarmSeverity.critical).length;
  return BoardWords.alarmButton(urgent: urgent, all: alarms.length);
}

/// The station's own offset from UTC, for every time on screen (contract 6.4): from
/// `local_time`; else from `now.started`; else from `next_hard.time`; else UTC, and the
/// screen says so ([known] false). Never the device's clock.
({Duration offset, bool known}) stationZone(StationStatus? status) {
  if (status == null) return (offset: Duration.zero, known: false);
  final local = status.localTime;
  if (local != null) return (offset: local.offset, known: true);
  final now = status.now;
  if (now != null) return (offset: now.started.offset, known: true);
  final hard = status.nextHard;
  if (hard != null) return (offset: hard.time.offset, known: true);
  return (offset: Duration.zero, known: false);
}

/// A station time of day in words, in the station's zone.
String stationClock(DateTime utc, Duration zone, {bool seconds = false}) =>
    Words.clockTime(utc.add(zone), seconds: seconds);

/// The items a person may **Play now**: the ones of the part of the log on air that have
/// not started (contract 9.2). The status lists at most three coming items; those that
/// start before the next timed item are in the part on air.
List<StatusItem> playNowChoices(StationStatus status) {
  final hard = status.nextHard?.time;
  return [
    for (final item in status.next)
      if (hard == null || item.started.instant.isBefore(hard.instant)) item,
  ];
}
