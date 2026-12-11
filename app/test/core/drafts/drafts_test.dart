// Drafts (design 8.4, 16 row A1; review I8): a draft of a day, undo and redo, kept until
// published or thrown away, behind a storage interface.

import 'dart:convert';

import 'package:aired_app/core/drafts/draft_store.dart';
import 'package:aired_app/core/drafts/log_draft.dart';
import 'package:flutter_test/flutter_test.dart';

Map<String, Object?> day(List<String> ids) => {
      'items': [for (final id in ids) {'id': id}],
    };

/// A shelf that can be told to fail, and that is slow, so saves overlap.
class SlowShelf extends MemoryTextShelf {
  bool failWrites = false;
  final List<String> writes = [];

  @override
  Future<void> write(String name, String text) async {
    await Future<void>.delayed(Duration.zero);
    await Future<void>.delayed(Duration.zero);
    if (failWrites) throw StateError('disk full');
    writes.add(name);
    await super.write(name, text);
  }
}

void main() {
  LogDraft start() => LogDraft.start(
        station: 'wxyz-fm',
        date: '2026-12-11',
        baseVersion: 3,
        log: day(['a', 'b']),
      );

  group('a draft', () {
    test('starts with no changes, made from a version', () {
      final d = start();
      expect(d.changes, 0);
      expect(d.baseVersion, 3);
      expect(d.canUndo, isFalse);
      expect(d.canRedo, isFalse);
    });

    test('every change can be undone and redone', () {
      final d1 = start().changed(day(['b', 'a']));
      final d2 = d1.changed(day(['b']));
      expect(d2.changes, 2);
      final u = d2.undo();
      expect(u.log, day(['b', 'a']));
      expect(u.canRedo, isTrue);
      final uu = u.undo();
      expect(uu.log, day(['a', 'b']));
      expect(uu.changes, 0);
      expect(uu.redo().redo().log, day(['b']));
    });

    test('a new change after an undo clears redo', () {
      final d = start().changed(day(['b'])).undo().changed(day(['c']));
      expect(d.canRedo, isFalse);
      expect(d.changes, 1);
    });

    test('undo is limited, oldest first', () {
      var d = start();
      for (var i = 0; i < LogDraft.maxSteps + 10; i++) {
        d = d.changed(day(['x$i']));
      }
      expect(d.changes, LogDraft.maxSteps);
    });

    test('"Apply my changes to the new version" keeps the day and the steps', () {
      final d = start().changed(day(['c'])).rebasedOn(5);
      expect(d.baseVersion, 5);
      expect(d.log, day(['c']));
      expect(d.canUndo, isTrue);
    });

    test('kept and read back exactly', () {
      final d = start().changed(day(['c'])).changed(day(['d'])).undo();
      final back = LogDraft.fromJson(jsonDecode(jsonEncode(d.toJson())), 'draft');
      expect(back.log, d.log);
      expect(back.changes, d.changes);
      expect(back.redo().log, day(['d']));
      expect(back.baseVersion, 3);
    });
  });

  for (final (name, make) in <(String, DraftStore Function())>[
    ('in memory', MemoryDraftStore.new),
    ('on a shelf', () => ShelfDraftStore(MemoryTextShelf())),
  ]) {
    group('a draft store $name', () {
      test('keeps a draft per station and day, until thrown away', () async {
        final store = make();
        const key = DraftKey('wxyz-fm', '2026-12-11');
        expect(await store.load(key), isNull);
        expect(await store.save(start().changed(day(['c']))), isTrue);
        expect((await store.load(key))!.log, day(['c']));
        expect(await store.list(), [key]);
        await store.discard(key);
        expect(await store.load(key), isNull);
        expect(await store.list(), isEmpty);
      });
    });
  }

  group('on a shelf (what survives the app closing)', () {
    test('a new store on the same shelf reads the draft back', () async {
      final shelf = MemoryTextShelf();
      await ShelfDraftStore(shelf).save(start().changed(day(['c'])));
      final again = ShelfDraftStore(shelf);
      expect((await again.load(const DraftKey('wxyz-fm', '2026-12-11')))!.log, day(['c']));
    });

    test('a damaged draft is kept aside, never overwritten, and read as missing', () async {
      final shelf = MemoryTextShelf();
      const key = DraftKey('wxyz-fm', '2026-12-11');
      shelf.texts[key.name] = '{"format": 1, "station": ';
      final store = ShelfDraftStore(shelf);
      expect(await store.load(key), isNull);
      expect(shelf.texts['${key.name}.damaged'], '{"format": 1, "station": ');
      expect(await store.list(), isEmpty);
    });

    test('saves are made one at a time, in order', () async {
      final shelf = SlowShelf();
      final store = ShelfDraftStore(shelf);
      final a = store.save(start().changed(day(['1'])));
      final b = store.save(start().changed(day(['2'])));
      await Future.wait([a, b]);
      final kept = await store.load(const DraftKey('wxyz-fm', '2026-12-11'));
      expect(kept!.log, day(['2']));
    });

    test('a save that fails says so and never throws', () async {
      final shelf = SlowShelf()..failWrites = true;
      expect(await ShelfDraftStore(shelf).save(start()), isFalse);
    });
  });
}
