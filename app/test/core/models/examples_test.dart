// Every model is tested by parsing the contract's own example files
// (aired/api-examples/*.json, read from disk), and the test fails if an example for a route
// the app core reads is not covered.

import 'dart:convert';
import 'dart:io';

import 'package:aired_app/core/json/json_fields.dart';
import 'package:aired_app/core/models/aired.dart';
import 'package:aired_app/core/models/alarm.dart';
import 'package:aired_app/core/models/answers.dart';
import 'package:aired_app/core/models/audit.dart';
import 'package:aired_app/core/models/log.dart';
import 'package:aired_app/core/models/me.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:flutter_test/flutter_test.dart';

typedef Parser = Object Function(Object? body);

/// The routes whose answers the app core models: every route the contract marks BUILT,
/// plus `GET /api/v1/me` (contract 3.6 and 4, which this track also implements).
/// Each: method, a pattern for the path, and the parser for a 2xx answer by status.
final List<(String, RegExp, Map<int, Parser>)> coreRoutes = [
  ('GET', RegExp(r'^/api/v1/stations$'), {200: stationsFromJson}),
  ('GET', RegExp(r'^/api/v1/stations/[a-z0-9-]+/status$'), {200: StationStatus.fromJson}),
  ('GET', RegExp(r'^/api/v1/stations/[a-z0-9-]+/log\?'), {200: StationLog.fromJson}),
  ('GET', RegExp(r'^/api/v1/stations/[a-z0-9-]+/aired(\?|$)'), {200: AiredDay.fromJson}),
  ('GET', RegExp(r'^/api/v1/stations/[a-z0-9-]+/alarms$'), {200: alarmsFromJson}),
  (
    'GET',
    RegExp(r'^/api/v1/stations/[a-z0-9-]+/alarms\?history=1$'),
    {200: alarmHistoryFromJson},
  ),
  ('GET', RegExp(r'^/api/v1/stations/[a-z0-9-]+/audit$'), {200: auditFromJson}),
  (
    'POST',
    RegExp(r'^/api/v1/stations/[a-z0-9-]+/commands$'),
    {200: CommandAnswer.fromJson, 202: CommandAsked.fromJson},
  ),
  ('GET', RegExp(r'^/api/v1/stations/[a-z0-9-]+/events(\?|$)'), {}),
  ('GET', RegExp(r'^/api/v1/me$'), {200: Me.fromJson}),
];

/// Routes that belong to other tracks (A5, A6, A8, Project 6, Plan 4's setup). An example on
/// one of these is not the core's; an example on a route in neither list fails the test, so
/// a new route is never skipped silently.
final List<(String?, RegExp)> otherTracksRoutes = [
  ('PUT', RegExp(r'/log\?')), // publishing a log: APP-A5
  (null, RegExp(r'/access$')),
  (null, RegExp(r'/waiting/')),
  (null, RegExp(r'/library')),
  (null, RegExp(r'/live(/|$)')),
  (null, RegExp(r'/streams')),
  (null, RegExp(r'/log/check')),
  (null, RegExp(r'/log/versions')),
  (null, RegExp(r'/alarms/seen$')),
  (null, RegExp(r'/contact$')),
  (null, RegExp(r'/assistant')),
  (null, RegExp(r'/settings$')),
  (null, RegExp(r'^/api/v1/setup/')),
  (null, RegExp(r'^/api/v1/system$')),
  (null, RegExp(r'^/api/v1/pairing')),
  (null, RegExp(r'^/api/v1/screens')),
  (null, RegExp(r'^/api/v1/overview$')),
];

Directory examplesDir() {
  // flutter test runs from aired/app.
  final dir = Directory('../api-examples');
  if (!dir.existsSync()) fail('aired/api-examples not found from ${Directory.current.path}');
  return dir;
}

void main() {
  final files = examplesDir().listSync().whereType<File>().where((f) => f.path.endsWith('.json')).toList()
    ..sort((a, b) => a.path.compareTo(b.path));

  final covered = <String>[];
  final notCore = <String>[];

  test('there are example files to read', () {
    expect(files.length, greaterThanOrEqualTo(190));
  });

  for (final file in files) {
    final name = file.uri.pathSegments.last.replaceAll('.json', '');
    test('example $name', () {
      final json = jsonDecode(file.readAsStringSync()) as Map<String, Object?>;
      expect(json['example'], name, reason: 'the example field names its file');
      final kind = json['kind']! as String;
      final since = json['since']! as String;

      switch (kind) {
        case 'ws':
          StationStatus.fromJson(json['message'], name);
          covered.add(name);
          return;
        case 'alarm':
          Alarm.fromJson(json['alarm'], name);
          covered.add(name);
          return;
        case 'scenario':
        case 'catalogue':
          // A timed script for the mock, and the list of alarm keys: no route answers them.
          expect(since == 'built' || since == 'app', isTrue);
          notCore.add(name);
          return;
        case 'http':
          break;
        default:
          fail('$name: kind "$kind" is new; decide whether the core reads it');
      }

      final request = json['request']! as Map<String, Object?>;
      final response = json['response']! as Map<String, Object?>;
      final method = request['method']! as String;
      final path = request['path']! as String;
      final status = response['status']! as int;
      final body = response['body'];

      final route = coreRoutes.where((r) => r.$1 == method && r.$2.hasMatch(path)).toList();
      if (route.isEmpty) {
        final other = otherTracksRoutes.any(
          (r) => (r.$1 == null || r.$1 == method) && r.$2.hasMatch(path),
        );
        // Error shapes are the same on every route; the core reads them all.
        if (status >= 400 && body != null) {
          ErrorBody.fromJson(body, name);
          covered.add(name);
          return;
        }
        if (!other) fail('$name: $method $path is on no list; decide who reads it');
        expect(since, isNot('built'), reason: '$name is BUILT but on no core route');
        notCore.add(name);
        return;
      }
      if (status >= 400) {
        ErrorBody.fromJson(body, name);
      } else {
        final parse = route.single.$3[status];
        if (parse == null) fail('$name: no parser for $status on $method $path');
        parse(body);
      }
      covered.add(name);
    });
  }

  tearDownAll(() {
    // Every file was decided one way or the other (a failure above already says which).
    expect(covered.length + notCore.length, files.length);
  });

  group('what the examples say, read back', () {
    Map<String, Object?> example(String name) =>
        jsonDecode(File('../api-examples/$name.json').readAsStringSync())
            as Map<String, Object?>;
    Object? body(String name) =>
        (example(name)['response']! as Map<String, Object?>)['body'];
    Object? message(String name) => example(name)['message'];
    Object? alarm(String name) => example(name)['alarm'];

    test('a full status', () {
      final s = StationStatus.fromJson(body('status.v2.everything'));
      expect(s.station, 'wxyz-fm');
      expect(s.isStarting, isFalse);
      expect(s.now!.title, 'Blue Sky Morning');
      expect(s.now!.started.offset, const Duration(hours: -5));
      expect(s.next, hasLength(3));
      expect(s.outputs.first.source, 'a');
      expect(s.outputs.first.offsetMs, 0.4);
      expect(s.engines, hasLength(2));
      expect(s.summary!.colour, 'amber');
      expect(s.waiting.single.id, 'w-20261211-0007');
      expect(s.displayName, 'WXYZ-FM');
      expect(s.logVersion, 3);
      expect(s.alarms.single.seen!.by, 'Sam (Studio tablet)');
      expect(s.assistantOnAir, isTrue);
    });

    test('a status as built today has none of the later fields, and that is fine', () {
      final s = StationStatus.fromJson(body('status.on-air'));
      expect(s.summary, isNull);
      expect(s.waiting, isEmpty);
      expect(s.assistantOnAir, isFalse);
      expect(s.displayName, 'wxyz-fm');
      expect(s.live, isNull);
    });

    test('the starting message', () {
      final s = StationStatus.fromJson(message('ws.status.starting'));
      expect(s.isStarting, isTrue);
      expect(s.ageMs, isNull);
      expect(s.now, isNull);
    });

    test('the short message', () {
      final s = StationStatus.fromJson(message('ws.status.short'));
      expect(s.short, isTrue);
      expect(s.playheadBlock, isNull);
      expect(s.engines, isEmpty);
      expect(s.outputs.first.device, isNull);
    });

    test("Project 6's live sources", () {
      final s = StationStatus.fromJson(body('status.live'));
      expect(s.outputs.first.liveClass, 'cover');
      expect(s.live!.sources.first.state, 'on_air');
      expect(s.streams.single.name, 'website');
    });

    test('the log, with and without the editor fields', () {
      final built = StationLog.fromJson(body('log.get'));
      expect(built.items.first.timing, 'hard');
      expect(built.items.first.audio, isNull);
      expect(built.fill.single.itemId, 'w0458+fill1');
      expect(built.sideItems, isEmpty);
      final v2 = StationLog.fromJson(body('log.get.side-items'));
      expect(v2.items.first.seconds, 10.0);
      expect(v2.sideItems, isNotEmpty);
      expect(v2.sideItems.first.containsKey('item_id'), isTrue);
    });

    test('what aired: gaps, fill rows, items, and live rows', () {
      final day = AiredDay.fromJson(body('aired.get'));
      expect(day.rows.first, isA<AiredGap>());
      final fill = day.rows[1] as AiredItemRow;
      expect(fill.playedAs, 'fill');
      expect(fill.kind, isNull);
      final notAired = day.rows[2] as AiredItemRow;
      expect(notAired.aired, isFalse);
      final live = AiredDay.fromJson(body('aired.get.live'));
      expect(live.rows.whereType<AiredLiveRow>().single.ended, 'break');
    });

    test('the audit, as built and with Plan 4', () {
      final lines = auditFromJson(body('audit.get'));
      expect(lines[1].result, 'duplicate');
      expect(lines[3].command, isNull);
      final p4 = auditFromJson(body('audit.get.plan4'));
      expect(p4[1].confirmedBy, 'Sam');
      expect(p4[2].code, 'never_for_assistant');
    });

    test('command answers', () {
      final skip = CommandAnswer.fromJson(body('commands.skip.duplicate'));
      expect(skip.duplicate, isTrue);
      expect(CommandAnswer.fromJson(body('commands.reload-log')).date, '2026-12-11');
      final asked = CommandAsked.fromJson(body('commands.live-on.phone.202-asked'));
      expect(asked.code, 'asked_studio');
      final err = ErrorBody.fromJson(body('error.403.not-allowed'));
      expect(err.code, 'not_allowed');
      expect(err.needs, 'air');
    });

    test('alarms: the three parts, needs_person, and the old way', () {
      final p = Alarm.fromJson(alarm('alarm.on-fallback'));
      expect(p.hasParts, isTrue);
      final old = Alarm.fromJson(alarm('alarm.as-built.silence'));
      expect(old.hasParts, isFalse);
      expect(old.needsPerson, isFalse);
      final unknown = Alarm.fromJson(alarm('alarm.unknown-key'));
      expect(unknown.severity, AlarmSeverity.warning);
      expect(Alarm.fromJson(alarm('alarm.output-down-main')).stem, 'output-down');
      final history = alarmHistoryFromJson(body('alarms.history'));
      expect(history.last.reason, 'supervisor restarted');
    });

    test('who am I', () {
      final me = Me.fromJson(body('me.screen'));
      expect(me.kind, 'screen');
      expect(me.stations.single.rights, {'look', 'air'});
      expect(me.capabilities, contains('roles'));
    });
  });

  group('wrong types are refused with a clear error', () {
    Map<String, Object?> status() =>
        Map.of((jsonDecode(File('../api-examples/status.on-air.json').readAsStringSync())
            as Map<String, Object?>)['response']! as Map<String, Object?>)['body']!
            as Map<String, Object?>;

    ModelError errorOf(void Function() f) {
      try {
        f();
      } on ModelError catch (e) {
        return e;
      }
      fail('expected a ModelError');
    }

    test('stopped as text', () {
      final s = status()..['stopped'] = 'no';
      final e = errorOf(() => StationStatus.fromJson(s));
      expect(e.path, 'status.stopped');
      expect(e.problem, 'expected true or false, got text');
    });

    test('a field a status always has, missing', () {
      final s = status()..remove('stopped');
      expect(errorOf(() => StationStatus.fromJson(s)).message, 'status.stopped: missing');
    });

    test('a fractional whole number', () {
      final s = status()..['age_ms'] = 40.5;
      expect(errorOf(() => StationStatus.fromJson(s)).problem, contains('whole number'));
    });

    test('a whole number written as 40.0 is accepted', () {
      final s = status()..['age_ms'] = 40.0;
      expect(StationStatus.fromJson(s).ageMs, 40);
    });

    test('a time without its offset', () {
      final s = status()..['time'] = '2026-12-11T20:14:07';
      expect(errorOf(() => StationStatus.fromJson(s)).problem, contains('offset'));
    });

    test('a wrong type deep inside names the whole path', () {
      final s = status();
      final now = Map.of(s['now']! as Map<String, Object?>)..['progress_ms'] = '12';
      s['now'] = now;
      expect(errorOf(() => StationStatus.fromJson(s)).path, 'status.now.progress_ms');
    });

    test('unknown fields are ignored', () {
      final s = status()..['something_new'] = {'a': 1};
      expect(StationStatus.fromJson(s).station, 'wxyz-fm');
    });

    test('not an object at all', () {
      expect(errorOf(() => StationStatus.fromJson([1, 2])).problem, 'expected an object, got a list');
    });
  });
}
