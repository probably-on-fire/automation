/// How long Aired's last few answers took (contract 8.6; design 11.2).
///
/// When the last few all took over 1.5 seconds a screen says, beside the controls,
/// "Slow connection: buttons take about 2 seconds." It never switches controls off for
/// slowness alone.
class AnswerTimes {
  AnswerTimes({this.window = 3, this.slowOver = const Duration(milliseconds: 1500)});

  /// How many of the latest answers are looked at.
  final int window;
  final Duration slowOver;
  final List<Duration> _last = [];

  void record(Duration took) {
    _last.add(took);
    if (_last.length > window) _last.removeAt(0);
  }

  /// True when the last [window] answers all took over [slowOver].
  bool get slow => _last.length == window && _last.every((d) => d > slowOver);

  void clear() => _last.clear();
}
