import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/ui/parts/level_meter.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import '../core/fakes.dart' show FakeClock;
import 'support.dart';

void main() {
  test('the word for a level: the louder side decides', () {
    expect(levelWordFor(null, null), LevelWord.unknown);
    expect(levelWordFor(-120, -120), LevelWord.silent);
    expect(levelWordFor(-60, -75), LevelWord.silent);
    expect(levelWordFor(-59.9, -120), LevelWord.quiet);
    expect(levelWordFor(-18.1, -30), LevelWord.quiet);
    expect(levelWordFor(-18, -30), LevelWord.ok);
    expect(levelWordFor(-12, -11), LevelWord.ok);
    expect(levelWordFor(-6, -6), LevelWord.ok);
    expect(levelWordFor(-30, -5.9), LevelWord.tooLoud);
    expect(levelWordFor(0, 0), LevelWord.tooLoud);
    expect(levelWordFor(null, -12), LevelWord.ok);
  });

  final states = <String, (double?, double?, String)>{
    'OK': (-12, -11, Words.levelOk),
    'QUIET': (-31, -29.6, Words.levelQuiet),
    'TOO LOUD': (-3, -1.2, Words.levelTooLoud),
    'SILENT': (-120, -120, Words.levelSilent),
    'NO READING': (null, null, Words.levelUnknown),
  };
  states.forEach((name, s) {
    testWidgets('$name: a bar, a figure and the word, for eyes and for a screen reader',
        (tester) async {
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: s.$1, rightDb: s.$2));
      expect(find.text(s.$3), findsOneWidget);
      expect(find.text(Words.levelTitle('main')), findsOneWidget);
      expect(find.byType(CustomPaint), findsWidgets);
      if (s.$1 != null) {
        expect(find.text(Words.levelDb(s.$1!.round())), findsWidgets);
      } else {
        expect(find.text(Words.levelNoFigure), findsNWidgets(2));
      }
      final data = tester.getSemantics(find.byType(LevelMeter)).getSemanticsData();
      expect(data.label, Words.levelTitle('main'));
      expect(data.value, contains(s.$3));
      expect(data.value, contains(Words.levelSideSpoken(Words.levelLeft, s.$1?.round())));
      expect(data.value, contains(Words.levelSideSpoken(Words.levelRight, s.$2?.round())));
    });
  });

  testWidgets('figures are whole dB, left and right', (tester) async {
    await pumpPart(tester, const LevelMeter(name: 'main', leftDb: -12.4, rightDb: -10.6));
    expect(find.text('-12 dB'), findsOneWidget);
    expect(find.text('-11 dB'), findsOneWidget);
  });

  testWidgets('slow: holds its value and says (slow), as the staleness rule asks',
      (tester) async {
    final rules = DisplayRules.of(Freshness.slow);
    await pumpPart(
      tester,
      LevelMeter(name: 'main', leftDb: -14, rightDb: -13, slow: rules.metersSaySlow),
    );
    expect(find.text(Words.slowMeters), findsOneWidget);
    expect(find.text(Words.levelOk), findsOneWidget);
    expect(tester.getSemantics(find.byType(LevelMeter)).getSemanticsData().value,
        contains(Words.slowMeters));
  });

  testWidgets("a talent's microphone says GOOD instead of OK", (tester) async {
    await pumpPart(
      tester,
      const LevelMeter(name: 'you', leftDb: -10, rightDb: -10, okWord: Words.levelGood),
    );
    expect(find.text(Words.levelGood), findsOneWidget);
    expect(find.text(Words.levelOk), findsNothing);
  });

  testWidgets('it draws the main output of a real status', (tester) async {
    final body = (example('status.fallback')['response']! as Map<String, Object?>)['body'];
    final status = StationStatus.fromJson(body);
    final main = status.outputs.first;
    await pumpPart(
      tester,
      LevelMeter(name: main.name, leftDb: main.peakL, rightDb: main.peakR),
    );
    expect(find.text('-16 dB'), findsNWidgets(2));
    expect(find.text(Words.levelOk), findsOneWidget);
  });

  group('what a screen reader is given is paced (M3)', () {
    String value(WidgetTester tester) =>
        tester.getSemantics(find.byType(LevelMeter)).getSemanticsData().value;

    testWidgets('ten frames a second of moving figures: the value changes at most once a '
        'second, and not at all for small moves', (tester) async {
      final clock = FakeClock();
      Future<void> show(double l, double r, {bool slow = false}) => pumpPart(
            tester,
            LevelMeter(name: 'main', leftDb: l, rightDb: r, slow: slow, clock: clock),
          );
      await show(-12, -11);
      final first = value(tester);
      expect(first, contains('left: -12 dB'));

      // Small moves for five seconds: never worth saying.
      final seen = <String>{first};
      for (var i = 0; i < 50; i++) {
        clock.advanceMs(100);
        await show(-12 + (i % 3) - 1, -11 + (i % 2));
        seen.add(value(tester));
      }
      expect(seen, {first});

      // Big moves ten times a second for three seconds: at most one change a second.
      var changes = 0;
      var last = value(tester);
      for (var i = 0; i < 30; i++) {
        clock.advanceMs(100);
        await show(i.isEven ? -9 : -15, -11);
        if (value(tester) != last) {
          changes++;
          last = value(tester);
        }
      }
      expect(changes, inInclusiveRange(1, 3));
      // What eyes see is never held back.
      expect(find.text(i30Figure), findsOneWidget);
    });

    testWidgets('a change of word is said, within a second', (tester) async {
      final clock = FakeClock();
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -12, rightDb: -12, clock: clock));
      clock.advanceMs(1000);
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -2, rightDb: -2, clock: clock));
      expect(value(tester), contains(Words.levelTooLoud));
      expect(find.text(Words.levelTooLoud), findsOneWidget);
    });
  });

  group('a screen reader is never left with an old word (N5)', () {
    String value(WidgetTester tester) =>
        tester.getSemantics(find.byType(LevelMeter)).getSemanticsData().value;

    testWidgets('a change of word is said at once, even a moment after the last value',
        (tester) async {
      final clock = FakeClock();
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -12, rightDb: -12, clock: clock));
      clock.advanceMs(100);
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -90, rightDb: -90, clock: clock));
      expect(value(tester), contains(Words.levelSilent));
      expect(value(tester), isNot(contains(Words.levelOk)));
    });

    testWidgets('"(slow)" and "(not live)" are said at once, and shown', (tester) async {
      final clock = FakeClock();
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -12, rightDb: -12, clock: clock));
      clock.advanceMs(100);
      await pumpPart(
        tester,
        LevelMeter(name: 'main', leftDb: -12, rightDb: -12, slow: true, clock: clock),
      );
      expect(value(tester), contains(Words.slowMeters));
      clock.advanceMs(100);
      await pumpPart(
        tester,
        LevelMeter(name: 'main', leftDb: -12, rightDb: -12, notLive: true, clock: clock),
      );
      expect(value(tester), contains(Words.levelNotLive));
      expect(value(tester), isNot(contains(Words.slowMeters)));
      expect(find.text(Words.levelNotLive), findsOneWidget);
    });

    testWidgets('figures that moved just before the picture froze are said when their '
        'second is up, with no further drawing by the screen', (tester) async {
      final clock = FakeClock();
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -12, rightDb: -12, clock: clock));
      clock.advanceMs(200);
      await pumpPart(tester, LevelMeter(name: 'main', leftDb: -17, rightDb: -17, clock: clock));
      expect(value(tester), contains('left: -12 dB'), reason: 'held back for now');
      // The screen stops rebuilding the meter. Only time passes.
      clock.advanceMs(800);
      await tester.pump(const Duration(milliseconds: 800));
      await tester.pump();
      expect(value(tester), contains('left: -17 dB'));
    });
  });
}

/// The figure on screen after the last frame of the fast loop above (i = 29: -15 dB).
const String i30Figure = '-15 dB';
