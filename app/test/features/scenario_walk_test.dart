// Walks every scenario file of the contract (`aired/api-examples/scenario.*.json`): plays
// each step into the board through a pretend Aired, and checks that the board shows what
// the step's `app_must_show` says.
//
// Three lists below keep this honest:
// - [walked]: the keys of `app_must_show` this test checks on the board.
// - [expectedDifferences]: entries where the scenario file and the contract disagree and
//   the app follows the contract. The files are not edited here; the list is for the
//   contract's owner. Each entry is checked to really differ, so a corrected file fails
//   this test until the entry is taken out.
// - [notWalked]: keys this walk does not check, each with the reason and where it is
//   tested instead.
// A key in a scenario file that is in none of the three fails the test.

import 'dart:convert';
import 'dart:io';

import 'package:aired_app/features/board/board_screen.dart';
import 'package:aired_app/features/board/board_words.dart';
import 'package:aired_app/features/board/screen_parts.dart';
import 'package:aired_app/ui/parts/bands.dart';
import 'package:aired_app/ui/parts/countdown.dart';
import 'package:aired_app/ui/parts/level_meter.dart';
import 'package:aired_app/ui/parts/summary_line.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

/// The keys checked on the board, step by step.
const Set<String> walked = {
  'mark',
  'band',
  'headline',
  'headline_line',
  'under_headline',
  'progress_bar',
  'top_line',
  'top_line_colour',
  'alarm_button',
  'controls_on',
  'controls_off',
  'under_top_line',
  'level_word',
  'on_air_title',
  'line',
  'meters',
  'countdowns',
  'removed',
  'offers',
  'full_screen',
  'result_line',
  'stop_sentence',
};

/// Where a scenario file and the contract disagree; the app follows the contract.
/// `(file, step, key)` to the reason.
const Map<(String, int, String), String> expectedDifferences = {
  // Call 2. Contract 6.2 row 6: while fallback audio is on air the item of the log is not
  // on air, so there is nothing to skip and Play now is off. The files list both as on.
  ('scenario.engines-stopped', 1, 'controls_on'):
      'FALLBACK: Skip and Play now are off (contract 6.2), the file lists them as on',
  ('scenario.engines-stopped', 2, 'controls_on'):
      'FALLBACK: Skip and Play now are off (contract 6.2), the file lists them as on',
  ('scenario.silent', 2, 'controls_on'):
      'FALLBACK: Skip and Play now are off (contract 6.2), the file lists them as on',
  // Call 5. The result line is "Aired answered: " and Aired's own `detail` (design 9.3:
  // Aired's words, never the app's). The files give a sentence of the old web page.
  ('scenario.normal-day', 2, 'result_line'):
      "the result line is Aired's own detail, not the page's sentence",
  ('scenario.slow', 2, 'result_line'):
      "the result line is Aired's own detail, not the page's sentence",
  ('scenario.stopped', 1, 'result_line'):
      "the result line is Aired's own detail, not the page's sentence",
  ('scenario.stopped', 3, 'result_line'):
      "the result line is Aired's own detail, not the page's sentence",
  // The band of an urgent alarm is "URGENT — <what happened>" (the app's words file,
  // design 11); the files write "URGENT: <what happened>".
  ('scenario.engines-stopped', 2, 'band'): 'the app writes "URGENT — …", the file "URGENT: …"',
  ('scenario.silent', 2, 'band'): 'the app writes "URGENT — …", the file "URGENT: …"',
  // The picture is "as of" the moment Aired made it: this step's message is from 3:14:23
  // and is 4 seconds old. The file's band says 3:14:23 and its headline 3:14:07 (the
  // time of step 0); the two cannot both be right.
  ('scenario.slow', 4, 'headline'): '"as of" is when Aired made the picture; the file is not',
  // A closed connection is known at once: contract 8.2 says "not live: over 3 s, or no
  // connection", and the app core goes not live the moment the connection closes. The
  // file keeps LIVE for 1.5 s and SLOW for 3 s after the drop, as if only messages had
  // stopped. ('*': the step as a whole; at least one of its entries must differ.)
  ('scenario.connection-dropped', 1, '*'):
      'no connection is not live at once (contract 8.2); the file still says LIVE',
  ('scenario.connection-dropped', 2, '*'):
      'no connection is not live at once (contract 8.2); the file says SLOW',
  // For the first minute the band of a display that is not live says when its picture
  // was made ("NOT LIVE — showing what was on air at …", design 9.2); the reason is
  // said once it has been gone a long time. The file gives the reason at once. To be
  // decided by the contract's owner; the band is the UI kit's.
  ('scenario.status-stale', 2, 'band'):
      'the band says "as of" first and the reason after a minute; the file says the reason',
};

/// Keys this walk does not check, and why.
const Map<String, String> notWalked = {
  // Not part of the first slice: the assistant's questions (scenario.assistant-asks).
  'wants': 'the assistant asking is not in the first slice',
  'why': 'the assistant asking is not in the first slice',
  'asked_by': 'the assistant asking is not in the first slice',
  'lapses_in': 'the assistant asking is not in the first slice',
  'buttons': 'the assistant asking is not in the first slice',
  'prompt_becomes': 'the assistant asking is not in the first slice',
  'other_screens': 'the assistant asking is not in the first slice',
  // Notes to the reader, not something on screen.
  'note': 'a note to the reader',
  // Tested by pressing, in board_controls_test.dart and board_safety_test.dart.
  'after_10_s': 'board_controls_test: "Stop with no answer…"',
  'question_becomes': 'board_controls_test: "the display stops being live with the question open…"',
  'beside_controls': 'screens_test / board_controls_test: the slow line after three slow answers',
  'skip_button': 'board_controls_test: "the button is off until Aired answers…"',
  'sends': 'board_controls_test: "…a second tap sends nothing"',
  // The station PC's own words (APP-A9's desktop part, not this slice's browser build).
  'on_station_pc': 'the desktop app on the station PC is not in the first slice',
  'on_station_pc_adds': 'board_screen_test covers the band; the safe-board line is the desktop part',
  // The mock-only "as built" files say what today's Aired shows on an alarm card.
  'alarm_card': 'screens_test: the alarm card shows Aired\'s three sentences as they are',
};

/// Scenario files not walked at all, and why.
const Map<String, String> filesNotWalked = {
  'scenario.assistant-asks': 'the assistant asking is not in the first slice',
};

const Map<String, String> _controlLabels = {
  'skip': BoardWords.skip, // not shown
  'play_now': BoardWords.playNow, // not shown
  'stop': BoardWords.stop, // not shown
};

void main() {
  final dir = Directory('../api-examples');
  final files = dir
      .listSync()
      .whereType<File>()
      .where((f) => RegExp(r'scenario\..*\.json$').hasMatch(f.path))
      .toList()
    ..sort((a, b) => a.path.compareTo(b.path));

  test('there are scenario files to walk', () {
    expect(files.length, greaterThanOrEqualTo(10));
  });

  test('every key of every app_must_show is walked, a known difference, or listed as not '
      'walked with its reason', () {
    for (final file in files) {
      final name = file.uri.pathSegments.last.replaceAll('.json', '');
      final steps = (jsonDecode(file.readAsStringSync()) as Map<String, Object?>)['steps']!
          as List<Object?>;
      for (final step in steps) {
        final show = (step! as Map<String, Object?>)['app_must_show'] as Map<String, Object?>?;
        for (final key in show?.keys ?? const <String>[]) {
          expect(
            walked.contains(key) || notWalked.containsKey(key),
            isTrue,
            reason: '$name: nobody checks "$key"',
          );
        }
      }
    }
  });

  final seenDifferences = <(String, int, String)>{};

  for (final file in files) {
    final name = file.uri.pathSegments.last.replaceAll('.json', '');
    if (filesNotWalked.containsKey(name)) continue;
    testWidgets('$name: the board shows what every step says', (tester) async {
      final aired = PretendStation();
      addTearDown(aired.close);
      await pumpScreen(
        tester,
        BoardScreen(
          session: aired.session,
          controller: aired.controller,
          onOpenAlarms: () {},
          onOpenMenu: () {},
          onPairAgain: () {},
        ),
      );
      await aired.start(tester);
      final steps = (jsonDecode(file.readAsStringSync()) as Map<String, Object?>)['steps']!
          as List<Object?>;
      var at = 0;
      var refuseUntil = -1;
      // Aired sends its status four times a second; a scenario file lists only the
      // moments that matter. Between them the last message keeps coming (as the mock
      // does), until the connection is dropped.
      Object? feed;
      var droppedAt = -1;
      for (var i = 0; i < steps.length; i++) {
        final step = steps[i]! as Map<String, Object?>;
        final to = step['at_ms']! as int;
        // A file of one moment only (the "as built" ones): that moment, with no wait.
        if (i == 0) at = to;
        // Time passes in small steps, as it does for a person watching.
        while (at < to) {
          final by = (to - at).clamp(0, 250);
          at += by;
          if (refuseUntil >= 0 && at >= refuseUntil) {
            aired.reachable = true;
            aired.getAnswers['/stations'] = 'stations.list';
            refuseUntil = -1;
          }
          aired.clock.advanceMs(by);
          await tester.pump();
          if (feed != null && at < to && aired.reachable && droppedAt < 0) {
            aired.sockets.last.send(feed);
            await tester.pump();
          }
        }
        await tester.pump();
        final http = step['http_example'] as String?;
        if (step['ws_drop'] == true) {
          final refuse = step['refuse_connections_ms'] as int?;
          if (http == 'error.401.no-token') {
            // The key was changed: Aired closes the connection and refuses the old key.
            aired.getAnswers['/stations'] = http!;
            aired.reachable = false;
          } else if (refuse != null) {
            // Nothing answers at that address: not the live status, not a request.
            refuseUntil = at + refuse;
            aired.reachable = false;
            aired.getAnswers['/stations'] = 'connection-fails';
          }
          feed = null;
          droppedAt = aired.sockets.length;
          await aired.sockets.last.drop();
          await tester.pump();
          await tester.pump();
        }
        // A step that is a command: the person presses, Aired answers with the example.
        if (http != null && http.startsWith('commands.')) {
          aired.commandAnswers.add(http);
          switch (http) {
            case 'commands.skip':
              await tester.tap(button(BoardWords.skip).first);
              await tester.pump();
              await tester.tap(button(BoardWords.skipYes).first);
            case 'commands.stop':
              final g =
                  await tester.startGesture(tester.getCenter(button(BoardWords.stop).first));
              for (var gone = 0; gone < 1100; gone += 100) {
                aired.clock.advanceMs(100);
                at += 100;
                await tester.pump(const Duration(milliseconds: 100));
              }
              await g.up();
            case 'commands.resume':
              await tester.tap(button(BoardWords.backToLog).first);
            default:
              fail('$name step $i: a command this walk does not know: $http');
          }
          await tester.pump();
          await tester.pump();
          await tester.pump();
        }
        // Then Aired's status of this step (after a command: the status that shows it).
        final message = step['ws_message'];
        if (message != null) {
          if (aired.sockets.isEmpty || !aired.reachable) {
            fail('$name step $i: a message with no connection');
          }
          // After a drop the app comes back by itself, trying at most every 10 seconds
          // (contract 8.3): the file's moment is when Aired can be reached again, and the
          // app is back within those seconds.
          for (var waited = 0; aired.sockets.length == droppedAt && waited < 11000; waited += 250) {
            aired.clock.advanceMs(250);
            await tester.pump();
          }
          expect(aired.sockets.length, isNot(droppedAt),
              reason: '$name step $i: the app did not connect again by itself');
          droppedAt = -1;
          feed = message;
          await aired.send(tester, message);
        }
        expect(tester.takeException(), isNull, reason: '$name step $i');

        final show = step['app_must_show'] as Map<String, Object?>?;
        if (show == null) continue;
        final wholeStep = expectedDifferences[(name, i, '*')];
        var differs = 0;
        for (final entry in show.entries) {
          final key = entry.key;
          if (!walked.contains(key)) continue;
          final where = '$name step $i ($key: ${entry.value})\n'
              'on screen: ${tester.widgetList<Text>(find.byType(Text)).map((t) => t.data).join(' | ')}';
          final problem = _check(tester, aired, key, entry.value, http);
          final known = expectedDifferences[(name, i, key)];
          if (wholeStep != null) {
            if (problem != null) differs++;
          } else if (known != null) {
            seenDifferences.add((name, i, key));
            expect(problem, isNotNull,
                reason: '$where is listed as an expected difference ($known) but the app '
                    'now shows what the file says: take it off the list');
          } else {
            expect(problem, isNull, reason: where);
          }
        }
        if (wholeStep != null) {
          seenDifferences.add((name, i, '*'));
          expect(differs, greaterThan(0),
              reason: '$name step $i is listed as an expected difference ($wholeStep) but '
                  'nothing in it differs: take it off the list');
        }
      }
    });
  }

  test('every expected difference was met on the walk', () {
    expect(seenDifferences, expectedDifferences.keys.toSet());
  });
}

Finder _inHeader(String text) =>
    find.descendant(of: find.byType(StationHeader), matching: find.text(text));

bool _shown(String text) => find.text(text).evaluate().isNotEmpty;
bool _shownWithin(String text) => find.textContaining(text).evaluate().isNotEmpty;

/// Null when the board shows what the scenario says; otherwise what is wrong.
String? _check(
  WidgetTester tester,
  PretendStation aired,
  String key,
  Object? want,
  String? httpExample,
) {
  switch (key) {
    case 'mark':
      return _inHeader(want! as String).evaluate().isNotEmpty ? null : 'the mark is not $want';
    case 'band':
      final bands = find.byType(TopBand).evaluate().isEmpty
          ? const <BandSpec?>[]
          : tester.widget<TopBand>(find.byType(TopBand).first).bands;
      final any = bands.any((b) => b != null);
      if (want == null) return any ? 'a band is shown' : null;
      // The band's words may be drawn as two texts (the sentence, and the standing line).
      // The files are written for a station PC at 127.0.0.1; the pretend one is elsewhere.
      final words = (want as String)
          .replaceAll('127.0.0.1', PretendStation.address.text)
          .split('. ').map((s) => s.endsWith('.') ? s : '$s.');
      for (final w in words) {
        if (!_shownWithin(w.replaceAll('..', '.')) &&
            !_shownWithin(w.substring(0, w.length - 1))) {
          return 'the band does not say "$w"';
        }
      }
      return null;
    case 'headline':
      final text = want! as String;
      if (text.startsWith('greyed')) {
        final asOf = RegExp("'(as of [^']+)'").firstMatch(text)!.group(1)!;
        return _shownWithin(asOf) ? null : 'not headed "$asOf"';
      }
      final headline = find.descendant(
        of: find.byType(BoardScreen),
        matching: find.text(text),
      );
      return headline.evaluate().isNotEmpty ? null : 'the headline is not $text';
    case 'headline_line':
    case 'under_headline':
    case 'top_line':
    case 'under_top_line':
    case 'level_word':
    case 'on_air_title':
    case 'alarm_button':
    case 'line':
    case 'full_screen':
      return _shown(want! as String) ? null : '"$want" is not shown';
    case 'result_line':
      return _shown(want! as String) ? null : '"$want" is not shown';
    case 'top_line_colour':
      final line = tester.widget<SummaryLine>(find.byType(SummaryLine).first);
      return line.summary.colour == want ? null : 'the top line is ${line.summary.colour}';
    case 'progress_bar':
      final there = find.byType(ProgressBar).evaluate().isNotEmpty;
      return there == want ? null : 'the progress bar is ${there ? '' : 'not '}shown';
    case 'controls_on':
    case 'controls_off':
      final on = key == 'controls_on';
      for (final control in (want! as List<Object?>).cast<String>()) {
        final bool isIt;
        if (control == 'back_to_log') {
          // Off, it reads "On the log" (the station is on its log already).
          final label = find.text(BoardWords.backToLog).evaluate().isEmpty
              ? BoardWords.onTheLog
              : BoardWords.backToLog;
          isIt = find.text(label).evaluate().isNotEmpty && isOn(tester, label);
        } else {
          final label = _controlLabels[control]!;
          isIt = find.text(label).evaluate().isNotEmpty && isOn(tester, label);
        }
        if (isIt != on) return '$control is ${isIt ? 'on' : 'off'}';
      }
      return null;
    case 'meters':
      return _shownWithin(Words.slowMeters) ? null : 'the meter is not marked (slow)';
    case 'countdowns':
      final c = tester.widget<Countdown>(find.byType(Countdown).first);
      return c.stoppedAsOf != null ? null : 'the countdown is still running';
    case 'removed':
      for (final type in [ProgressBar, Countdown, LevelMeter]) {
        if (find.byType(type).evaluate().isNotEmpty) return '$type is still shown';
      }
      return null;
    case 'offers':
      final text = want! as String;
      if (text.startsWith('Try again')) return null; // pressed in board_controls_test
      return _shown(text) ? null : '"$text" is not offered';
    case 'stop_sentence':
      for (final part in [BoardWords.stopSentence, Words.safeControlNotLive]) {
        if (!(want! as String).contains(part)) return 'the file does not hold "$part"';
        if (!_shownWithin(part)) return '"$part" is not shown';
      }
      return null;
  }
  return 'this walk does not know how to check "$key"';
}
