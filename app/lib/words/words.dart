/// Every sentence the app shows, in one place, so the owner can review the wording and it can
/// be translated later (design section 13).
///
/// Owner: track APP-A2 (look and parts). Track APP-A1 put the app core's sentences here first;
/// most are fixed by the contract (`docs/api/control-api-v2.md` sections 8 and 10) and must
/// not be reworded without changing the contract.
///
/// Aired's own sentences (alarm parts, refusals, `detail`, `summary`) are never here: the app
/// shows those exactly as Aired sends them.
///
/// **The wording rules** (design 15; the owner reviews this list):
/// - Plain, short words. Say what happened, what Aired did, and what to do.
/// - The same word for the same thing everywhere: "log" (never "schedule" or "playlist"),
///   "Back to log" (never "resume"), "on air", "alarm", "station PC".
/// - Words on a control are exactly the design's. State words are in capitals (ON AIR,
///   URGENT, TOO LOUD).
/// - Never blame the person, and never leave them guessing whether something was done.
/// - No widget under `lib/ui` holds a sentence of its own: `test/words/words_test.dart`
///   scans for that.
///
/// **Other languages later.** Every widget reads its words from here and nowhere else, so a
/// second language changes this folder only: each name below becomes a look-up in that
/// language's table (sentences with a gap in them are already functions, so word order can
/// change), and times and figures are already made here ([clockTime], [clockDuration]).
/// No widget needs touching.
abstract final class Words {
  // ---- The placeholder screen (APP-A9, until the board exists) ----
  static const String appName = 'Aired';
  static const String placeholderTitle = 'This is the Aired app.';
  static const String placeholderBody =
      'The screens for running a station are still being built. '
      'Nothing on this screen can change what is on air.';
  static String placeholderVersion(String version) => 'Version $version';

  // ---- How fresh the picture is (contract 8.2, 8.5; design 11.4) ----
  static const String markLive = '● LIVE';
  static const String markSlow = '◐ SLOW';
  static const String markNotLive = '○ NOT LIVE';
  static const String slowMeters = '(slow)';
  static String asOf(String time) => 'as of $time';
  static const String losingThisScreen = 'Losing this screen does not stop the station.';
  static const String starting = 'Aired is starting…';
  static String signedOut(String station) =>
      'This screen is no longer paired with $station.';
  static const String pairAgain = 'Pair again';
  static const String tryNow = 'Try now';
  static const String reasonNoNetwork = 'This device has no network';
  static String reasonCannotReach(String address) => "Can't reach the station PC at $address";
  static String reasonRelayNotConnected(String since) =>
      'The station PC is not connected to aired.com (since $since)';
  static const String reasonNotSending = 'Aired is not sending live status';
  static String onStationPc(String safeBoardAddress) =>
      'If you can hear the station, it is still playing. Open the safe board: '
      '$safeBoardAddress';

  // ---- Controls while not live (contract 8.4; design 9.2) ----
  static const String controlsOffNotLive =
      'Not connected: these are off until the live display is back.';
  static const String safeControlNotLive =
      'The display is not live. Aired will still be asked to stop the station.';
  static const String backToLogNotLive =
      'The display is not live. Aired will still be asked to go back to the log.';
  static const String endRemoteNotLive =
      'The display is not live. Aired will still be asked to take the remote off air.';
  static const String notSentNotLive = 'Not sent: the display is not live.';
  static const String notSentSignedOut =
      'Not sent: this screen is no longer paired with the station.';
  static const String notSentNoItem =
      'Not sent: nothing is on air for this button to act on.';

  // ---- Answers to a press (contract 10) ----
  static const String noAnswer = 'Aired did not answer, so it may not have been done.';
  static const String tryAgain = 'Try again';
  static String airedAnswered(String detail) => 'Aired answered: $detail';
  static const String waitingForPerson =
      'Nothing has been done yet: Aired is waiting for a person to answer.';
  static const String slowConnection = 'Slow connection: buttons take about 2 seconds.';

  /// The fixed, true reason sent with an on-air button (contract 9.5).
  static String fixedReason(String control, String screen) =>
      '$control pressed on the board ($screen)';

  // ---- Reading from Aired (the API client) ----
  static String cannotReachAired(String address) =>
      "Can't reach Aired at $address. Check this device's network and that the station PC "
      'is switched on. Aired keeps playing without this screen.';
  static const String answerUnreadable =
      "Aired's answer could not be read, so this screen did not use it. "
      'If this keeps happening, update the app.';
  static String notSentBadValue(String what) =>
      'Not sent: $what is not written the way Aired needs it.';
  static String httpStatusOnly(int status) =>
      'Aired refused this (HTTP $status) and gave no reason.';
  static const String failedMaybeDone =
      'Aired failed while carrying this out, so it may or may not have been done. '
      'Look at the status before pressing again.';
  static const String busy = 'Aired was busy and did nothing. You can try again.';

  // ---- Finding Aired on this PC (contract 3.2) ----
  static const String noAiredOnThisPc =
      'Aired is not set up on this computer, so this screen must be paired with a station.';
  static String airedSettingsUnreadable(String path) =>
      "Aired's settings file ($path) could not be read. Aired may be starting or being "
      'set up; this screen will try again.';
  static const String airedKeyMissing =
      "Aired's key file is not there yet. Aired may still be starting; this screen will "
      'try again.';

  // =====================================================================================
  // The parts (track APP-A2: lib/ui)
  // =====================================================================================

  // ---- Joining pieces for a screen reader ----
  static const String pause = ', ';
  static const String space = ' ';

  /// Ends a sentence that is kept without its full stop.
  static String sentence(String words) => '$words.';

  // ---- Times and figures ----
  /// A time of day on the station's clock: `3:14 pm`, or `3:14:07 pm` with seconds.
  static String clockTime(DateTime wallClock, {bool seconds = false}) {
    final h = wallClock.hour % 12 == 0 ? 12 : wallClock.hour % 12;
    final m = wallClock.minute.toString().padLeft(2, '0');
    final s = seconds ? ':${wallClock.second.toString().padLeft(2, '0')}' : '';
    return '$h:$m$s ${wallClock.hour < 12 ? 'am' : 'pm'}';
  }

  /// A length of time as figures: `0:07`, `45:53`, `1:02:03`.
  static String clockDuration(Duration d) {
    final total = d.inSeconds;
    final h = total ~/ 3600;
    final m = (total % 3600) ~/ 60;
    final s = (total % 60).toString().padLeft(2, '0');
    return h > 0 ? '$h:${m.toString().padLeft(2, '0')}:$s' : '$m:$s';
  }

  /// A length of time said aloud: `45 minutes 53 seconds`.
  static String spokenDuration(Duration d) {
    final total = d.inSeconds;
    final h = total ~/ 3600;
    final m = (total % 3600) ~/ 60;
    final s = total % 60;
    return [
      if (h > 0) h == 1 ? '1 hour' : '$h hours',
      if (m > 0) m == 1 ? '1 minute' : '$m minutes',
      if (s > 0 || total == 0) s == 1 ? '1 second' : '$s seconds',
    ].join(' ');
  }

  // ---- Any control ----
  static const String sending = 'Sending…';
  static const String controlOff = 'Off';
  static const String no = 'No';

  // ---- Hold to confirm (design 9.1, 9.3) ----
  static String holdHint(int seconds) =>
      seconds == 1 ? 'Hold for 1 second' : 'Hold for $seconds seconds';
  static const String holdKeepHolding = 'Keep holding…';
  static const String holdLetGo = 'Let go too soon: nothing was done.';
  static const String holdCancelled =
      'Cancelled: nothing was done. Hold with one finger, inside the button.';
  static const String holdWithoutAFinger =
      'With a keyboard or a screen reader, press it once and you will be asked to confirm.';
  static String holdAsk(String label) => '$label: are you sure?';

  /// The question as a screen reader hears it: with what will happen.
  static String holdAskSpoken(String label, String sentence) =>
      '$label: are you sure? $sentence';
  static const String holdAskExpired = 'Not answered in time: nothing was done.';
  static const String holdAskClosed = 'The question was closed: nothing was done.';
  static const String holdChanged = 'This button changed: nothing was done.';
  static const String holdAway = 'Cancelled: this screen was not in front. Nothing was done.';
  static const String holdYesNeedsHold =
      'With a finger or the mouse, hold the button above instead.';
  static String holdYes(String label) => 'Yes: $label';

  // ---- Level meter (design 8.1, 8.11) ----
  static String levelTitle(String name) => 'LEVEL ($name)';
  static const String levelLeftLetter = 'L';
  static const String levelRightLetter = 'R';
  static const String levelLeft = 'left';
  static const String levelRight = 'right';
  static String levelDb(int db) => '$db dB';
  static const String levelNoFigure = '--';
  static String levelSideSpoken(String side, int? db) =>
      db == null ? '$side: no reading' : '$side: $db dB';
  static const String levelOk = 'OK';
  static const String levelGood = 'GOOD';
  static const String levelQuiet = 'QUIET';
  static const String levelTooLoud = 'TOO LOUD';
  static const String levelSilent = 'SILENT';
  static const String levelUnknown = 'NO READING';
  static const String levelNotLive = '(not live)';

  // ---- Countdown (design 8.1) ----
  static const String countdownTitle = 'NEXT TIMED ITEM';
  static const String countdownNoFigure = '--:--';
  static const String countdownNone = 'No timed item is coming.';
  static const String countdownDue = 'DUE NOW';
  static String countdownSpoken(Duration left, String? what) =>
      what == null ? spokenDuration(left) : '${spokenDuration(left)} until $what';
  static String countdownStopped(String time) => 'Stopped: this was right at $time.';

  // ---- Alarm card (design 8.7; contract 11.1) ----
  static const String alarmUrgent = 'URGENT';
  static const String alarmWarning = 'WARNING';
  static const String alarmInfo = 'NOTE';
  static const String alarmHappened = 'WHAT HAPPENED';
  static const String alarmDoing = 'WHAT AIRED IS DOING';
  static const String alarmTodo = 'WHAT YOU SHOULD DO';
  static String alarmSince(String time) => 'since $time';
  static String alarmSinceFor(String time, Duration length) {
    final min = length.inMinutes;
    final String how;
    if (min < 1) {
      how = 'under 1 min';
    } else if (min < 60) {
      how = '$min min';
    } else {
      how = '${min ~/ 60} h ${min % 60} min';
    }
    return 'since $time ($how)';
  }

  static const String alarmContactNobody = "whoever looks after your station's computer";
  static String alarmNoPartsTodo(String? contact) =>
      'Nothing you need to do unless it stays. If it does, call '
      '${contact ?? alarmContactNobody}.';
  static String alarmCount(int count) => 'It has happened $count times.';
  static String alarmSeenBy(String who, String time) => 'Seen by $who, $time';
  static const String alarmSeenButton = "I'VE SEEN THIS";
  static const String alarmAskButton = 'Ask about this';
  static const String alarmDetailsButton = 'Details';

  // ---- Bands (design 8.0) ----
  static const String bandStopped =
      'STOPPED — the station is silent until someone presses Back to log.';
  static String bandUrgent(String sentence) => '$alarmUrgent — $sentence';
  static String bandNotLiveAsOf(String time) =>
      'NOT LIVE — showing what was on air at $time.';
  static const String bandNotLive = 'NOT LIVE — nothing has come from Aired yet.';
  static const String bandLiveAssist =
      'LIVE ASSIST — Aired waits for you to start each item.';
  static String bandRemoteOnAir(String who) => 'REMOTE ON AIR — $who.';
  static const String bandOpen = 'Open the alarms';

  // ---- The summary line (contract 11.1) ----
  static const String summaryNotConnected =
      'Not connected to Aired — showing the last thing known';

  // ---- The app core's sentences about a press (moved from lib/core/core_words.dart) ----
  static const String keyUnreadable =
      'Not sent: this device could not read its saved key for the station. Pair again if '
      'this keeps happening.';

  /// A press whose answer is not in yet: the same button again does nothing.
  static const String stillWaiting = 'Already sent: waiting for Aired to answer.';

  /// A press that was already sent: only **Try again** may send it again.
  static const String alreadySent =
      'Not sent again: this press was already sent. Press the button again for a new one.';

  /// The "Try again" after "busy" was used once already for that answer.
  static const String alreadyTriedAgain =
      'Not sent: Try again was already used for that answer. Press the button again.';

  /// Too long after the press for Aired to recognise it, so it cannot safely be repeated.
  static const String tooLateToTryAgain =
      'Too late to try again: Aired may or may not have done this. Look at what is on air, '
      'then press the button again if it is still needed.';

  /// Nothing to try again after this answer.
  static const String nothingToTryAgain = 'There is nothing to try again for this answer.';
}
