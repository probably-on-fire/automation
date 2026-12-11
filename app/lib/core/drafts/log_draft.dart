import '../json/json_fields.dart';
import 'log_edit.dart';

/// A draft of one day's log, kept on the device until published or thrown away (design 8.4;
/// contract 13.4). Nothing in it is on air and nothing has been sent.
///
/// It holds the day as it was in the version it was made from (`base`, `baseVersion`) and
/// the person's **edits** since ([edits]), not copies of the day (review N3, N9). The day
/// to publish ([log]) is the base with the edits applied. **Undo**/**Redo** move edits
/// between [edits] and the redo list.
///
/// Immutable: every change answers a new draft, which the editor saves.
class LogDraft {
  const LogDraft._({
    required this.station,
    required this.date,
    required this.baseVersion,
    required this.base,
    required this.edits,
    required this._redo,
  });

  /// A new draft of [log] (the version's log file, with `items`) for [station] on [date],
  /// made from [baseVersion] (0 when the day had no log). `DRAFT — not on air. 0 changes.`
  factory LogDraft.start({
    required String station,
    required String date,
    required int baseVersion,
    required Map<String, Object?> log,
  }) =>
      LogDraft._(
        station: station,
        date: date,
        baseVersion: baseVersion,
        base: _copy(log),
        edits: const [],
        redo: const [],
      );

  factory LogDraft.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    if (f.integer('format') != format) {
      throw ModelError(f.at('format'), 'a draft kept by another version of the app');
    }
    final baseVersion = f.integer('base_version');
    if (baseVersion < 0) throw ModelError(f.at('base_version'), 'must not be negative');
    final draft = LogDraft._(
      station: f.str('station'),
      date: f.date('date'),
      baseVersion: baseVersion,
      base: f.rawObject('base'),
      edits: List.unmodifiable(f.list('edits', LogEdit.fromJson)),
      redo: List.unmodifiable(f.list('redo', LogEdit.fromJson)),
    );
    // A kept draft whose edits no longer apply to its own base is damaged.
    if (draft._replay(draft.edits).problems.isNotEmpty) {
      throw ModelError(f.at('edits'), 'do not apply to the base');
    }
    return draft;
  }

  /// The layout of a kept draft. A draft in another layout is kept aside, never overwritten.
  static const int format = 2;

  final String station;

  /// The day, `YYYY-MM-DD`.
  final String date;

  /// The version the draft was made from: always sent as `base_version`.
  final int baseVersion;

  /// The day as it was in that version.
  final Map<String, Object?> base;

  /// The person's edits, oldest first.
  final List<LogEdit> edits;
  final List<LogEdit> _redo;

  /// The whole day with the edits applied: sent as `log`.
  Map<String, Object?> get log => _replay(edits).log;

  /// Changes made, for `DRAFT — not on air. N changes.`
  int get changes => edits.length;
  bool get canUndo => edits.isNotEmpty;
  bool get canRedo => _redo.isNotEmpty;

  /// The draft with [edit] made, or why it cannot be made (then the draft is unchanged).
  (LogDraft, String?) edit(LogEdit edit) {
    final items = _items(log);
    final made = edit.captured(items);
    final problem = made.applyTo(items);
    if (problem != null) return (this, problem);
    return (_with(edits: [...edits, made], redo: const []), null);
  }

  /// One step back; this draft when there is none.
  LogDraft undo() => canUndo
      ? _with(edits: edits.sublist(0, edits.length - 1), redo: [..._redo, edits.last])
      : this;

  /// One step forward again; this draft when there is none.
  LogDraft redo() =>
      canRedo ? _with(edits: [...edits, _redo.last], redo: _redo.sublist(0, _redo.length - 1)) : this;

  /// **Apply my changes to the new version** after someone else published (409
  /// `newer_version`): the person's edits replayed, one by one, onto [log], the newer
  /// version's own day. Edits that no longer fit are left out and listed, so the person
  /// sees each one; nothing of the other version is overwritten. The result is a draft on
  /// [version], which the person reviews and publishes as usual.
  Rebased rebaseOnto({required int version, required Map<String, Object?> log}) {
    final onto = LogDraft._(
      station: station,
      date: date,
      baseVersion: version,
      base: _copy(log),
      edits: const [],
      redo: const [],
    );
    final kept = <LogEdit>[];
    final dropped = <(LogEdit, String)>[];
    final items = _items(onto.base);
    for (final e in edits) {
      final problem = e.applyTo(items);
      if (problem == null) {
        kept.add(e);
      } else {
        dropped.add((e, problem));
      }
    }
    return Rebased(onto._with(edits: kept, redo: const []), dropped);
  }

  ({Map<String, Object?> log, List<String> problems}) _replay(List<LogEdit> list) {
    final day = _copy(base);
    final items = _items(day);
    final problems = <String>[];
    for (final e in list) {
      final p = e.applyTo(items);
      if (p != null) problems.add(p);
    }
    return (log: day, problems: problems);
  }

  LogDraft _with({required List<LogEdit> edits, required List<LogEdit> redo}) => LogDraft._(
        station: station,
        date: date,
        baseVersion: baseVersion,
        base: base,
        edits: List.unmodifiable(edits),
        redo: List.unmodifiable(redo),
      );

  Map<String, Object?> toJson() => {
        'format': format,
        'station': station,
        'date': date,
        'base_version': baseVersion,
        'base': base,
        'edits': [for (final e in edits) e.toJson()],
        'redo': [for (final e in _redo) e.toJson()],
      };
}

/// What "Apply my changes to the new version" did.
class Rebased {
  const Rebased(this.draft, this.dropped);

  /// The draft on the new version, with the edits that still fit.
  final LogDraft draft;

  /// Each edit that no longer fits, and why, in plain words.
  final List<(LogEdit, String)> dropped;
}

/// A deep copy of a log file (JSON), so a draft never shares lists with anything.
Map<String, Object?> _copy(Map<String, Object?> log) => _deep(log) as Map<String, Object?>;

Object? _deep(Object? v) => switch (v) {
      Map<Object?, Object?>() => <String, Object?>{
          for (final e in v.entries) e.key.toString(): _deep(e.value),
        },
      List<Object?>() => [for (final x in v) _deep(x)],
      _ => v,
    };

/// The day's `items`, as a list that edits change in place (made when missing).
List<Map<String, Object?>> _items(Map<String, Object?> day) {
  final raw = day['items'];
  final list = <Map<String, Object?>>[
    if (raw is List<Object?>)
      for (final i in raw)
        if (i is Map<String, Object?>) i,
  ];
  day['items'] = list;
  return list;
}
