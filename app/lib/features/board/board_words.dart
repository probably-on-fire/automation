import '../../words/words.dart';

/// Every sentence of the first slice's screens (the shell, the board, the alarms, what
/// aired) that is not already in `lib/words/words.dart`.
///
/// They are kept here because track APP-A3 may only change its own folders; the word list's
/// owner (APP-A2) moves them into `lib/words/words.dart` unchanged. No widget of these
/// screens holds a sentence of its own: `test/features/words_scan_test.dart` checks.
///
/// Aired's own sentences (alarm parts, `detail`, `summary`, refusals) are never here.
abstract final class BoardWords {
  // ---- The shell: finding a station ----
  static const String looking = 'Looking for Aired…';
  static const String connectTitle = 'Connect to a station';
  static const String connectBody =
      'Type the address of the station PC and the key Aired gave this screen. '
      'Nothing here changes what is on air.';
  static const String connectBodyBrowser =
      'This page was opened without its key. Open it again from Aired on the station PC, '
      'or paste the key here. Nothing here changes what is on air.';
  static const String addressLabel = 'Address of the station PC';
  static const String addressHint = 'For example 192.168.1.5:8787';
  static const String keyLabel = 'Key';
  static const String connect = 'Connect';
  static const String connecting = 'Connecting…';
  static const String badAddress =
      'That is not an address Aired answers to. Type the numbers of the station PC, like '
      '192.168.1.5 or 192.168.1.5:8787.';
  static const String badKey =
      'That is not a key. A key is 64 letters and figures; copy it whole.';
  static const String keyRefused =
      'Aired did not accept that key. Copy the key again from the station PC.';
  static const String noStation =
      'This Aired has no station yet. Finish setting Aired up on the station PC, then '
      'connect again.';
  static String version(String version) => 'Aired app, version $version';
  static const String thisScreen = 'Aired app';

  // ---- The header (design 8.0) ----
  static const String liveWord = 'LIVE';
  static const String slowWord = 'SLOW';
  static const String notLiveWord = 'NOT LIVE';
  static const String utc = 'UTC';
  static String stationTime(String time, {required bool utcOnly}) =>
      utcOnly ? '$time $utc' : time;
  static const String menu = 'Menu';
  static const String back = 'Back';
  static String alarmButton({required int urgent, required int all}) {
    if (urgent > 0) return '${Words.alarmUrgent}: $urgent';
    return all == 1 ? '1 alarm' : '$all alarms';
  }

  static const String noAlarms = 'No alarms';
  static const String alarmsNotKnown = 'Not known yet';
  static String countAsOf(String count, String asOf) => '$count, $asOf';

  // ---- The menu (design 8.0: Simple mode) ----
  static const String menuBoard = 'Board';
  static const String menuAired = 'What aired';
  static const String menuAlarms = 'Alarms';
  static String connectedTo(String address) => 'This screen talks to Aired at $address.';

  // ---- The headline (contract 6.2) ----
  static const String headStarting = 'STARTING';
  static const String headNotPlaying = 'NOT PLAYING';
  static const String headStopped = 'STOPPED';
  static const String headLive = 'LIVE';
  static const String headFallback = 'FALLBACK';
  static const String headSilence = 'SILENCE';
  static const String headOnAir = 'ON AIR';
  static const String lineStarting = 'Aired is starting; no status yet';
  static const String lineNotRunning = 'The sound output is not running';
  static const String lineNoDevice = 'The sound output is not playing (no sound device open)';
  static const String lineStopped = 'Silent (stopped)';
  static String lineLive(String name) => '$name is on air';
  static const String lineLiveUnnamed = 'A live source is on air';
  static const String lineFallback = 'Fallback audio is on air';
  static const String lineSilence = 'Nothing is reaching the output';
  static const String lineNothing = 'Nothing is on air';
  static String logIsAt(String title) => 'The log is at: $title';
  static const String fill = 'Fill';
  static const String nothingKnown = 'Nothing has come from Aired yet.';

  // ---- The summary sentence when Aired sends none (contract 11.1) ----
  static const String summaryNormal = 'ON AIR — everything is normal';
  static String summaryAttention(int alarms) => alarms == 1
      ? 'ON AIR — 1 thing needs attention'
      : 'ON AIR — $alarms things need attention';
  static String summaryOffAir(String line) => 'OFF AIR — $line';

  // ---- On air, next (design 8.1, 10) ----
  static const String next = 'NEXT';
  static const String nothingNext = 'Nothing more is planned.';
  static String gone(String length) => '$length gone';
  static String left(String length) => '$length left';
  static String progressSpoken(String gone, String left) => '$gone gone, $left left';
  static String timedItemAt(String time) => 'Timed item at $time';
  static String titleAndArtist(String title, String artist) => '$title — $artist';
  static const String mainOutput = 'main';

  // ---- The controls (design 8.1, 9.1, 10) ----
  static const String skip = 'SKIP THIS';
  static const String playNow = 'PLAY NOW…';
  static const String whatsWrong = "WHAT'S WRONG?";
  static const String stop = 'STOP';
  static const String backToLog = 'BACK TO LOG';
  static const String onTheLog = 'On the log';
  static const String alreadyStopped = 'The station is stopped';
  static const String stopSentence =
      'Stop the station? It will be SILENT until someone presses Back to log.';
  /// [named] is the item as `quoted` or `quotedWithTime` gives it.
  static String skipQuestion(String named) => 'Skip $named?';
  static String quoted(String title) => '"$title"';
  static String quotedWithTime(String title, String byTime) => '"$title" ($byTime)';
  static String startedAt(String what, String time) => 'the $what that started at $time';
  static String plannedFor(String what, String time) => 'the $what planned for $time';
  static const String kindSong = 'song';
  static const String kindSpot = 'spot';
  static const String kindId = 'station ID';
  static const String kindFill = 'fill';
  static const String kindItem = 'item';
  static const String skipYes = 'Skip it';
  static String skipAgainQuestion(String named) => 'Send Skip $named again?';
  static const String playNowChoose = 'Play which item now? Everything before it is skipped.';
  static const String playNowNothing =
      'There is nothing left to play in this part of the log.';
  static String playNowQuestion(String named) =>
      'Play $named now? Everything before it is skipped.';
  static const String playNowYes = 'Play it';
  static String playNowAgainQuestion(String named) => 'Send Play $named now again?';
  static const String sendAgain = 'Send it again';
  static const String close = 'Close';
  static String itemGone(String named) => '$named is no longer on air, so nothing was sent.';
  static const String reasonSkip = 'Skip';
  static const String reasonPlayNow = 'Play now';
  static const String reasonStop = 'Stop';
  static const String reasonBackToLog = 'Back to log';

  // ---- The result line (design 8.1, 9.3; contract 10) ----
  static const String checkWhatHappened = 'Check what happened';
  static const String checking = 'Asking Aired what happened…';
  static String confirmAgain(String control) => 'To send it again, use $control again now.';
  static const String nothingLeftToSendAgain =
      'That item is no longer on air or coming up, so there is nothing to send again.';

  // ---- Alarms (design 8.7) ----
  static const String alarmsTitle = 'Alarms';
  static const String alarmsNone = 'There are no alarms. Nothing needs you.';
  static const String alarmsNoneNotLive =
      'There were no alarms when this screen last heard from Aired.';
  static const String lastAired = 'THE LAST THINGS THAT AIRED';
  static const String history = 'HISTORY';
  static const String historyNone = 'No alarms have been raised.';
  static const String historyUnread = 'The history could not be read. It will be tried again.';
  static String historyLine({
    required String time,
    required String event,
    required String level,
    required String what,
  }) =>
      [time, event, if (level.isNotEmpty) level, what].join('  ');
  static const String reading = 'Reading…';
  static const String gallery = 'Parts gallery (debug builds only)';
  static const String eventRaised = 'Started';
  static const String eventCleared = 'Cleared';
  static String detailsKey(String key) => 'Key: $key';
  static String detailsRaised(String time) => 'Started at $time';
  static String detailsCount(int count) => count == 1 ? 'Happened once' : 'Happened $count times';

  // ---- What aired (design 8.6; contract 14) ----
  static const String airedTitle = 'What aired';
  static String airedFor(String date) => 'Log of ${logDate(date)}, newest first';

  /// A log date as Aired writes it (`2026-12-11`) in words: "11 December 2026". Anything
  /// else is shown as it is.
  static String logDate(String date) {
    final m = RegExp(r'^(\d{4})-(\d{2})-(\d{2})$').firstMatch(date);
    final month = m == null ? 0 : int.parse(m.group(2)!);
    if (m == null || month < 1 || month > 12) return date;
    return '${int.parse(m.group(3)!)} ${_months[month - 1]} ${m.group(1)}';
  }

  static const List<String> _months = [
    'January',
    'February',
    'March',
    'April',
    'May',
    'June',
    'July',
    'August',
    'September',
    'October',
    'November',
    'December',
  ];
  static const String airedNone = 'Nothing has aired yet for this log date.';
  static const String airedNoRecord = 'There is no record of what aired for this log date yet.';
  static const String airedUnread = 'What aired could not be read. It will be tried again.';
  static const String airedOnlyProblems = 'Only problems';
  static const String airedEverything = 'Show everything';
  static const String airedNoProblems = 'No problems: everything on this list aired.';
  static const String endedComplete = 'PLAYED IN FULL';
  static const String endedCut = 'CUT SHORT';
  static const String endedSkipped = 'SKIPPED';
  static const String endedDropped = 'DROPPED';
  static const String endedNotAired = 'DID NOT AIR';
  static const String endedCovered = 'COVERED BY LIVE';
  static const String playedFill = 'fill';
  static const String playedStandIn = 'stand-in';
  static String gapRow(String reason) => 'A gap in the record: $reason.';
  static String gapClockBack(String reason) =>
      'A gap in the record: $reason. The clock of the station PC moved back.';
  static String liveRow(String what, String ended) => 'LIVE: $what ($ended)';
  static String faults(String list) => 'Note: $list';
}
