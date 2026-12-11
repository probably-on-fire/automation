import 'dart:async';
import 'dart:convert';

import '../json/json_fields.dart';
import 'log_draft.dart';

/// Which draft: one per station and day.
class DraftKey {
  const DraftKey(this.station, this.date);
  final String station;
  final String date;

  /// The name the draft is kept under.
  String get name => 'aired.draft.$station.$date';

  @override
  bool operator ==(Object other) =>
      other is DraftKey && other.station == station && other.date == date;

  @override
  int get hashCode => Object.hash(station, date);

  @override
  String toString() => '$station $date';
}

/// Where log drafts are kept: on the device, until published or thrown away, across the app
/// closing (design 8.4). Never throws to a screen: a draft that cannot be read is answered
/// as missing and is kept aside, never overwritten.
abstract interface class DraftStore {
  Future<LogDraft?> load(DraftKey key);

  /// The drafts kept, for "You have a draft of Fri 11 Dec".
  Future<List<DraftKey>> list();

  /// Keeps [draft], replacing the one for its station and day. False when it could not be
  /// kept (the screen says so; the draft stays on screen).
  Future<bool> save(LogDraft draft);

  /// Thrown away, or published.
  Future<void> discard(DraftKey key);
}

/// Drafts in memory: tests, and anywhere nothing may be kept on the device.
class MemoryDraftStore implements DraftStore {
  final Map<DraftKey, LogDraft> _drafts = {};

  @override
  Future<LogDraft?> load(DraftKey key) async => _drafts[key];

  @override
  Future<List<DraftKey>> list() async => List.unmodifiable(_drafts.keys);

  @override
  Future<bool> save(LogDraft draft) async {
    _drafts[DraftKey(draft.station, draft.date)] = draft;
    return true;
  }

  @override
  Future<void> discard(DraftKey key) async => _drafts.remove(key);
}

/// Somewhere to keep named pieces of text on the device. The platform's own (a file in the
/// app's folder, or the browser's storage) is A5's to plug in; [DraftStore] logic is here
/// and tested with [MemoryTextShelf].
abstract interface class TextShelf {
  Future<String?> read(String name);
  Future<void> write(String name, String text);
  Future<void> delete(String name);

  /// Every name kept that starts with [prefix].
  Future<List<String>> names(String prefix);
}

class MemoryTextShelf implements TextShelf {
  final Map<String, String> texts = {};

  @override
  Future<String?> read(String name) async => texts[name];

  @override
  Future<void> write(String name, String text) async => texts[name] = text;

  @override
  Future<void> delete(String name) async => texts.remove(name);

  @override
  Future<List<String>> names(String prefix) async =>
      [for (final n in texts.keys) if (n.startsWith(prefix)) n];
}

/// Drafts kept as JSON on a [TextShelf].
/// - Writes are one at a time, in order, so two saves never mix.
/// - A kept draft that cannot be read is moved aside (`….damaged`), never overwritten or
///   lost, and answered as missing.
class ShelfDraftStore implements DraftStore {
  ShelfDraftStore(this._shelf);

  static const String _prefix = 'aired.draft.';
  static const String _damaged = '.damaged';

  final TextShelf _shelf;
  Future<void> _queue = Future.value();

  Future<T> _inTurn<T>(Future<T> Function() run) {
    final done = Completer<T>();
    _queue = _queue.then((_) async {
      try {
        done.complete(await run());
      } on Object catch (e, s) {
        done.completeError(e, s);
      }
    });
    return done.future;
  }

  @override
  Future<LogDraft?> load(DraftKey key) => _inTurn(() async {
        try {
          final text = await _shelf.read(key.name);
          if (text == null) return null;
          try {
            final draft = LogDraft.fromJson(jsonDecode(text), 'draft');
            if (DraftKey(draft.station, draft.date) != key) throw ModelError('draft', 'another day');
            return draft;
          } on Object {
            // Each damaged copy is kept under its own name (review N10).
            final taken = (await _shelf.names('${key.name}$_damaged')).toSet();
            var n = 1;
            while (taken.contains('${key.name}$_damaged.$n')) {
              n++;
            }
            await _shelf.write('${key.name}$_damaged.$n', text);
            await _shelf.delete(key.name);
            return null;
          }
        } on Object {
          return null;
        }
      });

  @override
  Future<List<DraftKey>> list() => _inTurn(() async {
        try {
          final names = await _shelf.names(_prefix);
          final keys = <DraftKey>[];
          for (final name in names) {
            if (name.contains(_damaged)) continue;
            final rest = name.substring(_prefix.length);
            final dot = rest.lastIndexOf('.');
            if (dot <= 0) continue;
            keys.add(DraftKey(rest.substring(0, dot), rest.substring(dot + 1)));
          }
          return keys;
        } on Object {
          return <DraftKey>[];
        }
      });

  @override
  Future<bool> save(LogDraft draft) => _inTurn(() async {
        try {
          await _shelf.write(DraftKey(draft.station, draft.date).name, jsonEncode(draft.toJson()));
          return true;
        } on Object {
          return false;
        }
      });

  @override
  Future<void> discard(DraftKey key) => _inTurn(() async {
        try {
          await _shelf.delete(key.name);
        } on Object {
          // Nothing to do: it is answered as missing next time if it cannot be read.
        }
      });
}
