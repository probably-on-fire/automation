import '../json/json_fields.dart';

/// One edit a person made to a draft log (design 8.4, step 2), recorded as what they did,
/// not as the day that resulted. Replaying the edits onto a newer version is how "Apply my
/// changes to the new version" works without overwriting anyone (review N3), and keeping
/// edits instead of whole days keeps a draft small (review N9).
///
/// Items are found by their `id` in the log file (contract 13.4). An edit that no longer
/// fits the day it is applied to answers why, and changes nothing.
sealed class LogEdit {
  const LogEdit();

  factory LogEdit.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    final op = f.str('op');
    return switch (op) {
      'remove' => RemoveItem(f.str('id'), before: f.objOrNull('before')?.raw),
      'insert' => InsertItem(f.rawObject('item'), after: f.strOrNull('after')),
      'move' => MoveItem(f.str('id'), after: f.strOrNull('after')),
      'set' => SetFields(f.str('id'), f.rawObject('to'), before: f.rawObject('before')),
      _ => throw ModelError(f.at('op'), 'not an edit this app knows'),
    };
  }

  Map<String, Object?> toJson();

  /// A plain sentence naming the edit, for "These changes no longer fit".
  String get describe;

  /// This edit with what it needs to notice someone else's change filled in from [items]
  /// (the day it is made on). Most edits need nothing.
  LogEdit captured(List<Map<String, Object?>> items) => this;

  /// Applies this edit to [items] (the log's `items`, changed in place). Returns why it
  /// does not fit, or null when it was applied.
  String? applyTo(List<Map<String, Object?>> items);
}

/// JSON values compared by value: lists and objects deeply (review R5).
bool jsonEquals(Object? a, Object? b) {
  if (a is Map<Object?, Object?> && b is Map<Object?, Object?>) {
    if (a.length != b.length) return false;
    for (final e in a.entries) {
      if (!b.containsKey(e.key) || !jsonEquals(e.value, b[e.key])) return false;
    }
    return true;
  }
  if (a is List<Object?> && b is List<Object?>) {
    if (a.length != b.length) return false;
    for (var i = 0; i < a.length; i++) {
      if (!jsonEquals(a[i], b[i])) return false;
    }
    return true;
  }
  if (a is num && b is num) return a == b;
  return a == b;
}

int _indexOf(List<Map<String, Object?>> items, String id) =>
    items.indexWhere((i) => i['id'] == id);

/// Where to put an item: after [after], or first when [after] is null. -1 when [after] is
/// not in the day.
int _insertAt(List<Map<String, Object?>> items, String? after) {
  if (after == null) return 0;
  final i = _indexOf(items, after);
  return i < 0 ? -1 : i + 1;
}

String _name(Map<String, Object?> item) =>
    (item['title'] as String?) ?? (item['id'] as String?) ?? 'an item';

/// **Remove** a row. [before] is the item as the person saw it when they removed it; if
/// someone else has changed it since, the removal is a conflict, not done (review R6).
class RemoveItem extends LogEdit {
  RemoveItem(this.id, {Map<String, Object?>? before})
      : before = before == null ? null : Map.unmodifiable(before);
  final String id;
  final Map<String, Object?>? before;

  @override
  Map<String, Object?> toJson() => {'op': 'remove', 'id': id, 'before': before};

  @override
  String get describe => 'Remove $id';

  @override
  LogEdit captured(List<Map<String, Object?>> items) {
    final i = _indexOf(items, id);
    return before != null || i < 0 ? this : RemoveItem(id, before: items[i]);
  }

  @override
  String? applyTo(List<Map<String, Object?>> items) {
    final i = _indexOf(items, id);
    if (i < 0) return '$id is no longer in the log, so it could not be removed.';
    final seen = before;
    if (seen != null && !jsonEquals(items[i], seen)) {
      return 'Someone else changed ${_name(items[i])}, so it was not removed. '
          'Remove it again if it should go.';
    }
    items.removeAt(i);
    return null;
  }
}

/// **Insert** an item (from the library) below another, or first.
class InsertItem extends LogEdit {
  InsertItem(Map<String, Object?> item, {this.after}) : item = Map.unmodifiable(item);
  final Map<String, Object?> item;
  final String? after;

  @override
  Map<String, Object?> toJson() => {'op': 'insert', 'item': item, 'after': after};

  @override
  String get describe => 'Add ${_name(item)}';

  @override
  String? applyTo(List<Map<String, Object?>> items) {
    final id = item['id'];
    if (id is! String) return '${_name(item)} has no id, so it could not be added.';
    if (_indexOf(items, id) >= 0) return '${_name(item)} is already in the log.';
    final at = _insertAt(items, after);
    if (at < 0) return '$after is no longer in the log, so ${_name(item)} could not go after it.';
    items.insert(at, Map.of(item));
    return null;
  }
}

/// **Move up / Move down** or a drag: the item goes after [after], or first.
class MoveItem extends LogEdit {
  const MoveItem(this.id, {this.after});
  final String id;
  final String? after;

  @override
  Map<String, Object?> toJson() => {'op': 'move', 'id': id, 'after': after};

  @override
  String get describe => 'Move $id';

  @override
  String? applyTo(List<Map<String, Object?>> items) {
    final from = _indexOf(items, id);
    if (from < 0) return '$id is no longer in the log, so it could not be moved.';
    final item = items.removeAt(from);
    final at = _insertAt(items, after);
    if (at < 0) {
      items.insert(from, item);
      return '$after is no longer in the log, so $id could not go after it.';
    }
    items.insert(at, item);
    return null;
  }
}

/// **Must start at…**, **No fixed time**, **Go on / Wait**, **May be dropped**: fields of
/// one item. [before] is what they were when the person changed them; if someone else has
/// since changed one of them to something else, the edit does not fit.
class SetFields extends LogEdit {
  SetFields(this.id, Map<String, Object?> to, {required Map<String, Object?> before})
      : to = Map.unmodifiable(to),
        before = Map.unmodifiable(before);
  final String id;
  final Map<String, Object?> to;
  final Map<String, Object?> before;

  @override
  Map<String, Object?> toJson() => {'op': 'set', 'id': id, 'to': to, 'before': before};

  @override
  String get describe => 'Change $id';

  @override
  String? applyTo(List<Map<String, Object?>> items) {
    final i = _indexOf(items, id);
    if (i < 0) return '$id is no longer in the log, so it could not be changed.';
    final item = items[i];
    for (final field in to.keys) {
      final now = item[field];
      if (!jsonEquals(now, before[field]) && !jsonEquals(now, to[field])) {
        return 'Someone else changed $field of ${_name(item)}, so your change was not made.';
      }
    }
    items[i] = {...item, ...to};
    return null;
  }
}
