// Drafts (design 8.4, 16 row A1): a draft of a day kept as the person's edits on top of the
// version it was made from (review I8, N3, N9); undo and redo; "Apply my changes to the new
// version" replays the edits and lists each one that no longer fits; kept until published
// or thrown away, behind a storage interface; publishing always carries the base version
// and stops on "someone else published".

import 'dart:convert';

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/drafts/draft_publisher.dart';
import 'package:aired_app/core/drafts/draft_store.dart';
import 'package:aired_app/core/drafts/log_draft.dart';
import 'package:aired_app/core/drafts/log_edit.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../fakes.dart';

Map<String, Object?> item(String id, [Map<String, Object?> more = const {}]) =>
    {'id': id, 'title': 'Title $id', 'timing': 'none', ...more};

Map<String, Object?> day(List<Object> items) => {
      'aired_log': 1,
      'station': 'wxyz-fm',
      'date': '2026-12-11',
      'items': [for (final i in items) i is String ? item(i) : i],
    };

List<Object?> ids(Map<String, Object?> log) =>
    [for (final i in log['items']! as List<Object?>) (i! as Map<String, Object?>)['id']];

/// A shelf that can be told to fail, and that is slow, so saves overlap.
class SlowShelf extends MemoryTextShelf {
  bool failWrites = false;

  @override
  Future<void> write(String name, String text) async {
    await Future<void>.delayed(Duration.zero);
    await Future<void>.delayed(Duration.zero);
    if (failWrites) throw StateError('disk full');
    await super.write(name, text);
  }
}

void main() {
  LogDraft start([List<Object> items = const ['a', 'b', 'c']]) => LogDraft.start(
        station: 'wxyz-fm',
        date: '2026-12-11',
        baseVersion: 3,
        log: day(items),
      );

  LogDraft edited(LogDraft d, LogEdit e) {
    final (next, problem) = d.edit(e);
    expect(problem, isNull);
    return next;
  }

  group('a draft is the version it was made from plus the edits', () {
    test('starts with no changes', () {
      final d = start();
      expect(d.changes, 0);
      expect(d.baseVersion, 3);
      expect(ids(d.log), ['a', 'b', 'c']);
    });

    test('remove, add, move and change fields', () {
      var d = start();
      d = edited(d, RemoveItem('b'));
      d = edited(d, InsertItem(item('x'), after: 'a'));
      d = edited(d, const MoveItem('c'));
      d = edited(d, SetFields('a', {'timing': 'hard'}, before: {'timing': 'none'}));
      expect(ids(d.log), ['c', 'a', 'x']);
      expect(((d.log['items']! as List)[1] as Map)['timing'], 'hard');
      expect(d.changes, 4);
      expect(ids(d.base), ['a', 'b', 'c'], reason: 'the base is never changed');
    });

    test('an edit that does not fit is refused and changes nothing', () {
      final d = start();
      final (same, problem) = d.edit(RemoveItem('zz'));
      expect(problem, contains('zz'));
      expect(identical(same, d), isTrue);
    });

    test('undo and redo step through the edits', () {
      var d = edited(start(), RemoveItem('a'));
      d = edited(d, RemoveItem('b'));
      final u = d.undo();
      expect(ids(u.log), ['b', 'c']);
      expect(ids(u.undo().log), ['a', 'b', 'c']);
      expect(ids(u.undo().redo().redo().log), ['c']);
      expect(edited(u, RemoveItem('c')).canRedo, isFalse);
    });

    test('kept small: edits, not copies of the day (review N9)', () {
      final big = start([for (var i = 0; i < 500; i++) 'i$i']);
      var d = big;
      for (var i = 0; i < 100; i++) {
        d = edited(d, MoveItem('i$i', after: 'i499'));
      }
      final size = jsonEncode(d.toJson()).length;
      expect(size, lessThan(jsonEncode(big.toJson()).length * 2));
    });

    test('kept and read back exactly', () {
      var d = edited(start(), InsertItem(item('x'), after: 'c'));
      d = edited(d, SetFields('a', {'timing': 'hard'}, before: {'timing': 'none'}));
      d = d.undo();
      final back = LogDraft.fromJson(jsonDecode(jsonEncode(d.toJson())), 'draft');
      expect(back.log, d.log);
      expect(back.changes, 1);
      expect(((back.redo().log['items']! as List).first as Map)['timing'], 'hard');
    });
  });

  group('"Apply my changes to the new version" (review N3)', () {
    test("replays the person's edits onto the other version, keeping its changes", () {
      // Mine: remove b, add x after c.
      var mine = edited(start(), RemoveItem('b'));
      mine = edited(mine, InsertItem(item('x'), after: 'c'));
      // Sam's version 4: added n first, and changed c.
      final sams = day(['n', 'a', 'b', item('c', {'timing': 'hard'})]);
      final r = mine.rebaseOnto(version: 4, log: sams);
      expect(r.dropped, isEmpty);
      expect(r.draft.baseVersion, 4);
      expect(ids(r.draft.log), ['n', 'a', 'c', 'x']);
      expect(((r.draft.log['items']! as List)[2] as Map)['timing'], 'hard',
          reason: "Sam's change is kept, not overwritten");
    });

    test('each edit that no longer fits is listed, and left out', () {
      var mine = edited(start(), RemoveItem('b'));
      mine = edited(mine, InsertItem(item('x'), after: 'c'));
      mine = edited(mine, SetFields('a', {'timing': 'hard'}, before: {'timing': 'none'}));
      // Sam removed b and c, and made a soft.
      final sams = day([item('a', {'timing': 'soft'})]);
      final r = mine.rebaseOnto(version: 4, log: sams);
      expect(r.dropped.map((d) => d.$1), [isA<RemoveItem>(), isA<InsertItem>(), isA<SetFields>()]);
      expect(r.dropped[0].$2, contains('no longer in the log'));
      expect(r.dropped[1].$2, contains('could not go after'));
      expect(r.dropped[2].$2, contains('Someone else changed timing'));
      expect(r.draft.log['items'], sams['items'], reason: "Sam's day, untouched");
      expect(r.draft.changes, 0);
    });

    test('the same change made by both is fine', () {
      final mine = edited(start(), SetFields('a', {'timing': 'hard'}, before: {'timing': 'none'}));
      final r = mine.rebaseOnto(version: 4, log: day([item('a', {'timing': 'hard'}), 'b']));
      expect(r.dropped, isEmpty);
    });
  });

  group('fix round 3: conflicts found by value (R5, R6)', () {
    test('R6: removing an item someone else changed is a conflict, not done', () {
      final mine = edited(start(), RemoveItem('b'));
      final sams = day(['a', item('b', {'timing': 'hard'}), 'c']);
      final r = mine.rebaseOnto(version: 4, log: sams);
      expect(r.dropped.single.$2, startsWith('Someone else changed Title b'));
      expect(ids(r.draft.log), ['a', 'b', 'c']);
    });

    test('R6: removing an item nobody changed still applies', () {
      final mine = edited(start(), RemoveItem('b'));
      final r = mine.rebaseOnto(version: 4, log: day(['n', 'a', 'b', 'c']));
      expect(r.dropped, isEmpty);
      expect(ids(r.draft.log), ['n', 'a', 'c']);
    });

    test('R5: list and object fields compare by value', () {
      final d = start([item('a', {'tags': ['x', 'y'], 'cue': {'in': 1.5}}), 'b']);
      final changed = edited(d, SetFields('a', {'tags': ['z']}, before: {'tags': ['x', 'y']}));
      final back = LogDraft.fromJson(jsonDecode(jsonEncode(changed.toJson())), 'draft');
      expect(back.changes, 1, reason: 'a reloaded draft is not "damaged"');
      final r = back.rebaseOnto(version: 4, log: day([item('a', {'tags': ['x', 'y']}), 'b']));
      expect(r.dropped, isEmpty, reason: 'equal lists are equal');
      final removed = edited(d, RemoveItem('a'));
      final r2 = removed.rebaseOnto(
          version: 4, log: day([item('a', {'tags': ['x', 'y'], 'cue': {'in': 1.5}}), 'b']));
      expect(r2.dropped, isEmpty);
      expect(jsonEquals([1, {'a': 2}], [1.0, {'a': 2}]), isTrue);
      expect(jsonEquals({'a': 1}, {'a': 1, 'b': null}), isFalse);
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
        expect(await store.save(edited(start(), RemoveItem('a'))), isTrue);
        expect(ids((await store.load(key))!.log), ['b', 'c']);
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
      await ShelfDraftStore(shelf).save(edited(start(), RemoveItem('a')));
      final again = ShelfDraftStore(shelf);
      expect(ids((await again.load(const DraftKey('wxyz-fm', '2026-12-11')))!.log), ['b', 'c']);
    });

    test('each damaged draft is kept aside under its own name (review N10)', () async {
      final shelf = MemoryTextShelf();
      const key = DraftKey('wxyz-fm', '2026-12-11');
      final store = ShelfDraftStore(shelf);
      shelf.texts[key.name] = 'first damaged';
      expect(await store.load(key), isNull);
      shelf.texts[key.name] = 'second damaged';
      expect(await store.load(key), isNull);
      expect(shelf.texts['${key.name}.damaged.1'], 'first damaged');
      expect(shelf.texts['${key.name}.damaged.2'], 'second damaged');
      expect(await store.list(), isEmpty);
    });

    test('saves are made one at a time, in order', () async {
      final store = ShelfDraftStore(SlowShelf());
      await Future.wait([
        store.save(edited(start(), RemoveItem('a'))),
        store.save(edited(start(), RemoveItem('b'))),
      ]);
      final kept = await store.load(const DraftKey('wxyz-fm', '2026-12-11'));
      expect(ids(kept!.log), ['a', 'c']);
    });

    test('a save that fails says so and never throws', () async {
      final shelf = SlowShelf()..failWrites = true;
      expect(await ShelfDraftStore(shelf).save(start()), isFalse);
    });
  });

  group('publishing', () {
    late List<Map<String, Object?>> sent;
    late List<(int, Object?)> answers;
    late MemoryDraftStore store;

    DraftPublisher publisher() => DraftPublisher(
          client: AiredApiClient(
            address: const AiredAddress('192.168.1.5'),
            key: () async => 'k' * 64,
            httpClient: MockClient((r) async {
              expect(r.method, 'PUT');
              expect(r.url.path, '/api/v1/stations/wxyz-fm/log');
              expect(r.url.query, 'date=2026-12-11');
              sent.add(jsonDecode(r.body) as Map<String, Object?>);
              final (status, body) = answers.removeAt(0);
              return http.Response(jsonEncode(body), status);
            }),
          ),
          station: 'wxyz-fm',
          freshness: () => Freshness.live,
          labelSourceApp: () => true,
          store: store,
        );

    setUp(() {
      sent = [];
      store = MemoryDraftStore();
    });

    test('sends the whole day with its base version; on success the draft goes', () async {
      answers = [(200, exampleBody('log.put'))];
      final d = edited(start(), RemoveItem('b'));
      await store.save(d);
      final r = await publisher().publish(d, reason: 'Programme change', who: 'Sam');
      expect(r, isA<Published>());
      expect((r as Published).version, 4);
      expect(r.message, startsWith('Published as version 4.'));
      expect(sent.single['base_version'], 3);
      expect(ids(sent.single['log']! as Map<String, Object?>), ['a', 'c']);
      expect(sent.single['reason'], 'Programme change');
      expect(sent.single['request_id'], isA<String>());
      expect(await store.list(), isEmpty);
    });

    test('"someone else published" is a stop: nothing sent again, the draft kept', () async {
      answers = [(409, exampleBody('log.put.409-newer-version'))];
      final d = edited(start(), RemoveItem('b'));
      await store.save(d);
      final r = await publisher().publish(d, reason: 'Programme change');
      expect(r, isA<NewerVersion>());
      expect((r as NewerVersion).version, 4);
      expect(r.message, startsWith('Sam published a newer version'));
      expect(sent, hasLength(1));
      expect(await store.list(), hasLength(1));
    });

    test('a log that would not play: not published, Aired\'s sentence, draft kept', () async {
      answers = [(422, exampleBody('log.put.422-would-not-play'))];
      final d = start();
      await store.save(d);
      final r = await publisher().publish(d, reason: 'x');
      expect(r, isA<NotPublished>());
      expect(r.message, 'The log was not published: 1 item would not play.');
      expect(await store.list(), hasLength(1));
    });
  });
}
