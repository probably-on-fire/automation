/// Every sentence the app shows, in one place, so the owner can review the wording and it can
/// be translated later (design section 13).
///
/// Owner: track APP-A2 (look and parts). Track APP-A1 put the app core's sentences here first;
/// most are fixed by the contract (`docs/api/control-api-v2.md` sections 8 and 10) and must
/// not be reworded without changing the contract.
///
/// Aired's own sentences (alarm parts, refusals, `detail`, `summary`) are never here: the app
/// shows those exactly as Aired sends them.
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
}
