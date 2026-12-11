/// Sentences the app core itself shows, added in fix round 1. They live here because the
/// core's task may only change `lib/core`; A2, which owns `lib/words/words.dart`, moves them
/// there.
abstract final class CoreWords {
  static const String keyUnreadable =
      "Not sent: this device could not read its saved key for the station. Pair again if "
      'this keeps happening.';

  /// A press whose answer is not in yet: the same button again does nothing.
  static const String stillWaiting = 'Already sent: waiting for Aired to answer.';

  /// A press that was already used (sent, or refused): only **Try again** may repeat one.
  static const String alreadyUsed =
      'Not sent: this press was already used. Press the button again for a new one.';

  /// A press made too long ago, or before the app was away: it needs a fresh press.
  static const String pressTooOld =
      'Not sent: that was too long ago. Press the button again if it is still needed.';

  /// After no answer, what Aired's own record says (review N4).
  static String lookedUpDone(String? detail) =>
      'Aired did it${detail == null || detail.isEmpty ? '' : ': $detail'}.';
  static String lookedUpNotDone(String? error) =>
      'Aired did not do it${error == null || error.isEmpty ? '' : ': $error'}.';
  static String lookedUpOther(String result) =>
      'Aired received it; its record says "$result". Look at what is on air.';
  static const String lookedUpNoRecord =
      'Aired has no record of it. Look at what is on air before pressing again.';

  static String publishedAs(int? version) =>
      version == null ? 'Published.' : 'Published as version $version.';

  /// A publish whose answer was lost had in fact been published.
  static String publishedEarlier(int? version) =>
      'Your earlier publish did go through${version == null ? '' : ' as version $version'}. '
      'Nothing more was changed.';

  /// The newer version is the person's own earlier publish.
  static String newerIsYours(int? version) =>
      'Your earlier publish did go through${version == null ? '' : ' as version $version'}. '
      'Your later changes are kept as a draft.';

  /// After no answer: a repeat with the same id is a send, so it is confirmed again.
  static const String confirmToRepeat =
      'Aired did not answer. To send it again, confirm the button again.';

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
