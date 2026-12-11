/// A time as Aired writes it: RFC 3339 text with its UTC offset (contract 2.4).
///
/// Dart's `DateTime.parse` keeps the instant but throws the offset away; screens need the
/// offset, because a time that belongs to a log item is shown in the station's own time,
/// never the device's. This keeps both, and the text exactly as it came.
class StationTime implements Comparable<StationTime> {
  const StationTime._(this.text, this.instant, this.offset);

  /// The text exactly as Aired sent it.
  final String text;

  /// The moment, in UTC.
  final DateTime instant;

  /// The offset the text was written with (zero for `Z`).
  final Duration offset;

  static final RegExp _shape = RegExp(
    r'^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(\.\d+)?([Zz]|([+-])(\d{2}):(\d{2}))$',
  );

  /// Null when [text] is not an RFC 3339 time with an offset. A time without an offset is
  /// refused: read as the device's own zone it would be wrong.
  static StationTime? tryParse(String text) {
    final m = _shape.firstMatch(text);
    if (m == null) return null;
    final DateTime instant;
    try {
      instant = DateTime.parse(text).toUtc();
    } on FormatException {
      return null;
    }
    var offset = Duration.zero;
    if (m.group(9) != null) {
      final minutes = int.parse(m.group(10)!) * 60 + int.parse(m.group(11)!);
      offset = Duration(minutes: m.group(9) == '-' ? -minutes : minutes);
    }
    return StationTime._(text, instant, offset);
  }

  /// The wall-clock time in the time's own offset, as a `DateTime` whose fields read that
  /// clock (it is marked UTC only so that Dart does not move it to the device's zone).
  DateTime get wallClock => instant.add(offset);

  /// The same moment written in another offset (for `local_time` when it is missing:
  /// contract 6.4).
  DateTime wallClockAt(Duration otherOffset) => instant.add(otherOffset);

  @override
  int compareTo(StationTime other) => instant.compareTo(other.instant);

  @override
  bool operator ==(Object other) =>
      other is StationTime && other.instant == instant && other.offset == offset;

  @override
  int get hashCode => Object.hash(instant, offset);

  @override
  String toString() => text;
}
