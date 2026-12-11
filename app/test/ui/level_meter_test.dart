import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/ui/parts/level_meter.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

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
}
