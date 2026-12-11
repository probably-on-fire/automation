import '../time/station_time.dart';

/// Aired sent JSON this app cannot use: a field of the wrong type, or one a route always
/// sends that is missing. [path] names the field (`status.now.item_id`).
///
/// Fields the app does not know are never an error (contract section 4, "A client must").
class ModelError implements Exception {
  ModelError(this.path, this.problem);

  final String path;
  final String problem;

  /// For logs and reports; a screen shows `Words.answerUnreadable` instead.
  String get message => '$path: $problem';

  @override
  String toString() => 'ModelError($message)';
}

/// Reads one JSON object, field by field, with the field's path in every error.
///
/// `x(key)` needs the field present and not null. `xOrNull(key)` takes a missing field or
/// `null` as null. Either refuses a value of the wrong type.
class JsonFields {
  JsonFields(this.raw, this.path);

  /// [value] must be a JSON object.
  factory JsonFields.of(Object? value, String path) {
    if (value is Map<String, Object?>) return JsonFields(value, path);
    if (value is Map) {
      return JsonFields(
        value.map((k, v) => MapEntry(k.toString(), v as Object?)),
        path,
      );
    }
    throw ModelError(path, 'expected an object, got ${describe(value)}');
  }

  final Map<String, Object?> raw;
  final String path;

  String at(String key) => path.isEmpty ? key : '$path.$key';

  bool has(String key) => raw.containsKey(key);

  bool isNull(String key) => raw[key] == null;

  Object? _need(String key) {
    if (!raw.containsKey(key)) throw ModelError(at(key), 'missing');
    final v = raw[key];
    if (v == null) throw ModelError(at(key), 'is null where a value is needed');
    return v;
  }

  String str(String key) => readString(_need(key), at(key));
  String? strOrNull(String key) => raw[key] == null ? null : readString(raw[key], at(key));

  int integer(String key) => readInt(_need(key), at(key));
  int? intOrNull(String key) => raw[key] == null ? null : readInt(raw[key], at(key));

  double number(String key) => readNumber(_need(key), at(key));
  double? numberOrNull(String key) =>
      raw[key] == null ? null : readNumber(raw[key], at(key));

  bool boolean(String key) => readBool(_need(key), at(key));
  bool? boolOrNull(String key) => raw[key] == null ? null : readBool(raw[key], at(key));

  /// A day, exactly `YYYY-MM-DD` (contract 2.2).
  String date(String key) => readDate(_need(key), at(key));
  String? dateOrNull(String key) => raw[key] == null ? null : readDate(raw[key], at(key));

  StationTime time(String key) => readTime(_need(key), at(key));
  StationTime? timeOrNull(String key) =>
      raw[key] == null ? null : readTime(raw[key], at(key));

  JsonFields obj(String key) => JsonFields.of(_need(key), at(key));
  JsonFields? objOrNull(String key) =>
      raw[key] == null ? null : JsonFields.of(raw[key], at(key));

  /// A list that must be there; [item] reads each element.
  List<T> list<T>(String key, T Function(Object? value, String path) item) =>
      readList(_need(key), at(key), item);

  /// A list that may be missing or null: then empty.
  List<T> listOrEmpty<T>(String key, T Function(Object? value, String path) item) =>
      raw[key] == null ? <T>[] : readList(raw[key], at(key), item);

  /// The field exactly as it came (an object), for things the app must carry through
  /// unchanged, such as a log's side items.
  Map<String, Object?> rawObject(String key) => obj(key).raw;
}

String describe(Object? v) => switch (v) {
      null => 'null',
      String() => 'text',
      bool() => 'true/false',
      int() => 'a whole number',
      double() => 'a number',
      List<Object?>() => 'a list',
      Map<Object?, Object?>() => 'an object',
      _ => v.runtimeType.toString(),
    };

String readString(Object? v, String path) {
  if (v is String) return v;
  throw ModelError(path, 'expected text, got ${describe(v)}');
}

int readInt(Object? v, String path) {
  if (v is int) return v;
  // A whole number written as 40.0 is still a whole number (and in a browser every JSON
  // number is a double).
  if (v is double && v.isFinite && v == v.truncateToDouble()) return v.toInt();
  throw ModelError(path, 'expected a whole number, got ${describe(v)}');
}

double readNumber(Object? v, String path) {
  if (v is num) return v.toDouble();
  throw ModelError(path, 'expected a number, got ${describe(v)}');
}

bool readBool(Object? v, String path) {
  if (v is bool) return v;
  throw ModelError(path, 'expected true or false, got ${describe(v)}');
}

final RegExp _date = RegExp(r'^\d{4}-\d{2}-\d{2}$');

String readDate(Object? v, String path) {
  final s = readString(v, path);
  if (!_date.hasMatch(s)) throw ModelError(path, 'expected a date YYYY-MM-DD, got "$s"');
  return s;
}

StationTime readTime(Object? v, String path) {
  final s = readString(v, path);
  final t = StationTime.tryParse(s);
  if (t == null) {
    throw ModelError(path, 'expected an RFC 3339 time with its offset, got "$s"');
  }
  return t;
}

List<T> readList<T>(Object? v, String path, T Function(Object? value, String path) item) {
  if (v is! List) throw ModelError(path, 'expected a list, got ${describe(v)}');
  return [for (var i = 0; i < v.length; i++) item(v[i], '$path[$i]')];
}

List<String> readStringList(Object? v, String path) => readList(v, path, readString);
