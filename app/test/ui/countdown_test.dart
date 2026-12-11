import 'package:aired_app/ui/gallery.dart' show longTitle;
import 'package:aired_app/ui/parts/countdown.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

void main() {
  testWidgets('running: the figures and what it counts down to', (tester) async {
    await pumpPart(
      tester,
      const Countdown(
        remaining: Duration(minutes: 45, seconds: 53),
        what: 'News at 4:00 pm',
      ),
    );
    expect(find.text('45:53'), findsOneWidget);
    expect(find.text('News at 4:00 pm'), findsOneWidget);
    expect(find.text(Words.countdownTitle), findsOneWidget);
    final data = tester.getSemantics(find.byType(Countdown)).getSemanticsData();
    expect(data.label, Words.countdownTitle);
    expect(data.value, '45 minutes 53 seconds until News at 4:00 pm');
  });

  testWidgets('over an hour, and the last seconds', (tester) async {
    await pumpPart(
      tester,
      const Countdown(remaining: Duration(hours: 1, minutes: 2, seconds: 3)),
    );
    expect(find.text('1:02:03'), findsOneWidget);
    await pumpPart(tester, const Countdown(remaining: Duration(seconds: 7)));
    expect(find.text('0:07'), findsOneWidget);
  });

  for (final left in [Duration.zero, const Duration(seconds: -4), const Duration(minutes: -3)]) {
    testWidgets('at or past its time ($left) it says DUE NOW, not 0:00 or a minus figure',
        (tester) async {
      await pumpPart(tester, Countdown(remaining: left, what: 'News at 4:00 pm'));
      expect(find.text(Words.countdownDue), findsOneWidget);
      expect(find.text('0:00'), findsNothing);
      expect(find.textContaining('-'), findsNothing);
      expect(tester.getSemantics(find.byType(Countdown)).getSemanticsData().value,
          '${Words.countdownDue}, News at 4:00 pm');
    });
  }

  testWidgets('one second before its time it still counts', (tester) async {
    await pumpPart(tester, const Countdown(remaining: Duration(seconds: 1)));
    expect(find.text('0:01'), findsOneWidget);
    expect(find.text(Words.countdownDue), findsNothing);
  });

  testWidgets('a very long name takes two lines at most; a screen reader gets all of it',
      (tester) async {
    Future<double> heightWith(String what) async {
      await pumpPart(
        tester,
        Countdown(remaining: const Duration(minutes: 3), what: what),
        width: 320,
        textScale: 2,
      );
      return tester.getSize(find.byType(Countdown)).height;
    }

    final long = await heightWith(longTitle);
    final longer = await heightWith('$longTitle $longTitle');
    expect(long, longer);
    expect(tester.getSemantics(find.byType(Countdown)).getSemanticsData().value,
        contains('$longTitle $longTitle'));
  });

  testWidgets('not live: stopped, and says the time it was last right', (tester) async {
    await pumpPart(
      tester,
      const Countdown(
        remaining: Duration(minutes: 46, seconds: 8),
        what: 'News at 4:00 pm',
        stoppedAsOf: '3:13:52 pm',
      ),
    );
    expect(find.text('46:08'), findsOneWidget);
    expect(find.text(Words.countdownStopped('3:13:52 pm')), findsOneWidget);
    expect(tester.getSemantics(find.byType(Countdown)).getSemanticsData().value,
        contains(Words.countdownStopped('3:13:52 pm')));
  });

  testWidgets('no timed item coming', (tester) async {
    await pumpPart(tester, const Countdown(remaining: null));
    expect(find.text(Words.countdownNoFigure), findsOneWidget);
    expect(find.text(Words.countdownNone), findsOneWidget);
    expect(tester.getSemantics(find.byType(Countdown)).getSemanticsData().value,
        Words.countdownNone);
  });

  testWidgets('a wall screen can make the figures as big as it needs', (tester) async {
    await pumpPart(
      tester,
      const Countdown(remaining: Duration(minutes: 5), figureSize: 120),
      width: 1200,
    );
    expect(tester.getSize(find.text('5:00')).height, greaterThanOrEqualTo(120));
  });

  testWidgets('figures too wide for the space shrink to fit instead of clipping',
      (tester) async {
    await pumpPart(
      tester,
      const Countdown(remaining: Duration(hours: 11, minutes: 22, seconds: 33)),
      width: 200,
      textScale: 2,
    );
    final fitted = tester.getSize(find.byType(FittedBox));
    expect(fitted.width, lessThanOrEqualTo(200 - 32));
    expect(tester.takeException(), isNull);
  });
}
