/// Sentences the app core itself shows, added in fix round 1. They live here because the
/// core's task may only change `lib/core`; A2, which owns `lib/words/words.dart`, moves them
/// there.
abstract final class CoreWords {
  static const String keyUnreadable =
      "Not sent: this device could not read its saved key for the station. Pair again if "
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
