import '../json/json_fields.dart';

/// A draft of one day's log, kept on the device until published or thrown away (design 8.4;
/// contract 13.4). Nothing in it is on air and nothing has been sent.
///
/// It holds the whole day as the log file `PUT …/log` sends (`log`), the version it was made
/// from (`base_version`), and every step for **Undo** and **Redo**. The app never works out
/// timing itself: the editor asks Aired to check the draft after each change.
///
/// Immutable: every change answers a new draft, which the editor saves.
class LogDraft {
  const LogDraft._({
    required this.station,
    required this.date,
    required this.baseVersion,
    required this.log,
    required this._undo,
    required this._redo,
  });

  /// A new draft of [log] for [station] on [date], made from [baseVersion] (0 when the day
  /// had no log). `DRAFT — not on air. 0 changes.`
  factory LogDraft.start({
    required String station,
    required String date,
    required int baseVersion,
    required Object? log,
  }) =>
      LogDraft._(
        station: station,
        date: date,
        baseVersion: baseVersion,
        log: log,
        undo: const [],
        redo: const [],
      );

  factory LogDraft.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    if (f.integer('format') != format) {
      throw ModelError(f.at('format'), 'a draft kept by another version of the app');
    }
    final baseVersion = f.integer('base_version');
    if (baseVersion < 0) throw ModelError(f.at('base_version'), 'must not be negative');
    if (!f.has('log')) throw ModelError(f.at('log'), 'missing');
    return LogDraft._(
      station: f.str('station'),
      date: f.date('date'),
      baseVersion: baseVersion,
      log: f.raw['log'],
      undo: List.unmodifiable(f.listOrEmpty('undo', (v, _) => v)),
      redo: List.unmodifiable(f.listOrEmpty('redo', (v, _) => v)),
    );
  }

  /// The layout of a kept draft. A draft in another layout is kept aside, never overwritten.
  static const int format = 1;

  /// The most Undo steps kept; the oldest go first.
  static const int maxSteps = 100;

  final String station;

  /// The day, `YYYY-MM-DD`.
  final String date;

  /// The version the draft was made from: sent as `base_version`.
  final int baseVersion;

  /// The whole day as it is in the draft now: sent as `log`.
  final Object? log;

  final List<Object?> _undo;
  final List<Object?> _redo;

  /// Changes made (the Undo steps there are), for `DRAFT — not on air. N changes.`
  int get changes => _undo.length;
  bool get canUndo => _undo.isNotEmpty;
  bool get canRedo => _redo.isNotEmpty;

  /// The draft after one change: the new whole day. Redo is cleared.
  LogDraft changed(Object? newLog) {
    final undo = [..._undo, log];
    return _with(
      log: newLog,
      undo: undo.length > maxSteps ? undo.sublist(undo.length - maxSteps) : undo,
      redo: const [],
    );
  }

  /// One step back; this draft when there is none.
  LogDraft undo() => canUndo
      ? _with(
          log: _undo.last,
          undo: _undo.sublist(0, _undo.length - 1),
          redo: [..._redo, log],
        )
      : this;

  /// One step forward again; this draft when there is none.
  LogDraft redo() => canRedo
      ? _with(
          log: _redo.last,
          undo: [..._undo, log],
          redo: _redo.sublist(0, _redo.length - 1),
        )
      : this;

  /// "Apply my changes to the new version": the same day on top of [version], after
  /// someone else published (409 `newer_version`). The steps are kept.
  LogDraft rebasedOn(int version) => LogDraft._(
        station: station,
        date: date,
        baseVersion: version,
        log: log,
        undo: _undo,
        redo: _redo,
      );

  LogDraft _with({required Object? log, required List<Object?> undo, required List<Object?> redo}) =>
      LogDraft._(
        station: station,
        date: date,
        baseVersion: baseVersion,
        log: log,
        undo: List.unmodifiable(undo),
        redo: List.unmodifiable(redo),
      );

  Map<String, Object?> toJson() => {
        'format': format,
        'station': station,
        'date': date,
        'base_version': baseVersion,
        'log': log,
        'undo': _undo,
        'redo': _redo,
      };
}
