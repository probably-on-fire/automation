/// Something that breaks the link between a person's action and the picture it was made on
/// (fix round 2, review N1 and N2). The command sender kills pending Try agains on these.
enum Interruption {
  /// The app went to the background, or came back.
  suspended,

  /// The wall clock jumped against the steady clock: the device probably slept.
  clockJump,

  /// The screen went from live to not live, or back.
  stalenessChanged,

  /// The person left the screen the press was made on. Screens report this themselves.
  navigatedAway;

  /// Kills every Try again, the same-id ones included: time may have passed unseen.
  bool get killsEverything => this == suspended || this == clockJump;
}
