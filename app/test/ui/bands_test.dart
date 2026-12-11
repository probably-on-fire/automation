import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/ui/parts/bands.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/controls_off.dart';
import 'package:aired_app/ui/parts/shape_mark.dart';
import 'package:aired_app/ui/parts/summary_line.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

BandSpec? fresh(Freshness level, {NotLiveReason? reason, VoidCallback? onTryNow, String? pc}) =>
    BandSpec.forFreshness(
      FreshnessReading(level: level, reason: reason),
      asOf: '3:13:52 pm',
      address: '192.168.1.5',
      safeBoardAddress: pc,
      onTryNow: onTryNow,
    );

/// The band's own node for a screen reader (its words; the Try now button is another).
Finder bandNode() =>
    find.descendant(of: find.byType(Band), matching: find.byType(Semantics)).first;

String bandText(WidgetTester tester) =>
    tester.getSemantics(bandNode()).getSemanticsData().label;

void main() {
  group('which band', () {
    test('live and slow need none; signed out is a full screen, not a band', () {
      expect(fresh(Freshness.live), isNull);
      expect(fresh(Freshness.slow), isNull);
      expect(fresh(Freshness.signedOut), isNull);
    });

    test('only one shows, and the highest in the list wins', () {
      final urgent = BandSpec.urgentAlarm(exampleAlarm('alarm.on-fallback'));
      final all = [
        BandSpec.remoteOnAir('Sam (phone)'),
        const BandSpec.liveAssist(),
        fresh(Freshness.starting),
        fresh(Freshness.notLive),
        urgent,
        const BandSpec.stopped(),
        null,
      ];
      final order = <int>[];
      final left = [...all];
      while (true) {
        final best = TopBand.pick(left);
        if (best == null) break;
        order.add(best.rank);
        left.remove(best);
      }
      expect(order, [1, 2, 3, 4, 5, 6]);
      expect(TopBand.pick(const [null]), isNull);
    });
  });

  testWidgets('no band: nothing is drawn', (tester) async {
    await pumpPart(tester, TopBand(bands: [fresh(Freshness.live), null]));
    expect(find.byType(Band), findsNothing);
  });

  testWidgets('STOPPED: red, a square, and what to do about it', (tester) async {
    await pumpPart(tester, const TopBand(bands: [BandSpec.liveAssist(), BandSpec.stopped()]));
    expect(find.text(Words.bandStopped), findsOneWidget);
    expect(tester.widget<ShapeMark>(find.byType(ShapeMark)).shape, AiredShape.square);
    expect(find.text(Words.bandLiveAssist), findsNothing);
  });

  testWidgets('on fallback: the urgent alarm in Aired\'s words; tapping opens the alarms',
      (tester) async {
    var opened = 0;
    final alarm = exampleAlarm('alarm.on-fallback');
    await pumpPart(
      tester,
      TopBand(bands: [BandSpec.urgentAlarm(alarm, onOpen: () => opened++)]),
    );
    expect(find.text('URGENT — ${alarm.happened}'), findsOneWidget);
    expect(tester.widget<ShapeMark>(find.byType(ShapeMark)).shape, AiredShape.triangle);
    await tester.tap(find.text('URGENT — ${alarm.happened}'));
    expect(opened, 1, reason: 'a finger may tap anywhere on the band');
  });

  testWidgets('keyboard: "Open the alarms" on the urgent band can be reached and pressed',
      (tester) async {
    var opened = 0;
    var other = 0;
    final alarm = exampleAlarm('alarm.on-fallback');
    await pumpPart(
      tester,
      Column(
        children: [
          TopBand(bands: [BandSpec.urgentAlarm(alarm, onOpen: () => opened++)]),
          BigButton.local(
            label: 'SKIP THIS',
            
            autofocus: true,
            onPressed: () => other++,
          ),
        ],
      ),
    );
    await tester.pump();
    // The band sits above the controls, so it comes before them: Shift+Tab goes back to it.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();
    final open = find.widgetWithText(BigButton, Words.bandOpen);
    expect(open, findsOneWidget);
    expect(
      tester.widget<ButtonBox>(find.descendant(of: open, matching: find.byType(ButtonBox))).focused,
      isTrue,
      reason: 'it shows the focus mark',
    );
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    expect(opened, 1);
    expect(other, 0);
    final data = tester.getSemantics(open).getSemanticsData();
    expect(data.flagsCollection.isButton, isTrue);
    expect(data.label, Words.bandOpen);
  });

  testWidgets('a band given both a thing to open and an action keeps both (N6)',
      (tester) async {
    final pressed = <String>[];
    await pumpPart(
      tester,
      Band(
        BandSpec(
          rank: 2,
          signal: Signal.urgent,
          shape: AiredShape.triangle,
          sentences: const ['URGENT — sample.'],
          onOpen: () => pressed.add('open'),
          actionLabel: Words.tryNow,
          onAction: () => pressed.add('try'),
        ),
      ),
    );
    await tester.tap(find.text(Words.tryNow));
    await tester.tap(find.text(Words.bandOpen));
    expect(pressed, ['try', 'open']);
  });

  testWidgets('an urgent band with nothing to open has no button', (tester) async {
    await pumpPart(tester, Band(BandSpec.urgentAlarm(exampleAlarm('alarm.on-fallback'))));
    expect(find.byType(BigButton), findsNothing);
  });

  testWidgets('an urgent alarm raised the old way uses its one sentence', (tester) async {
    final alarm = exampleAlarm('alarm.as-built.on-fallback');
    await pumpPart(tester, Band(BandSpec.urgentAlarm(alarm)));
    expect(find.text('URGENT — ${alarm.text}'), findsOneWidget);
  });

  testWidgets('NOT LIVE (stale data): amber, a ring, as of when, and the reassurance',
      (tester) async {
    await pumpPart(tester, Band(fresh(Freshness.notLive)!));
    expect(
      bandText(tester),
      'NOT LIVE — showing what was on air at 3:13:52 pm. '
      'Losing this screen does not stop the station.',
    );
    expect(tester.widget<ShapeMark>(find.byType(ShapeMark)).shape, AiredShape.ring);
    expect(find.text(Words.tryNow), findsNothing);
  });

  testWidgets('NOT LIVE with no picture at all says so', (tester) async {
    final spec = BandSpec.forFreshness(
      const FreshnessReading(level: Freshness.notLive),
      address: '192.168.1.5',
    )!;
    await pumpPart(tester, Band(spec));
    expect(bandText(tester), startsWith(Words.bandNotLive));
    expect(bandText(tester), contains(Words.losingThisScreen));
  });

  final reasons = <NotLiveReason, String>{
    NotLiveReason.noNetwork: 'This device has no network.',
    NotLiveReason.cannotReach: "Can't reach the station PC at 192.168.1.5.",
    NotLiveReason.notSending: 'Aired is not sending live status.',
  };
  reasons.forEach((reason, sentence) {
    testWidgets('long gone (${reason.name}): says why and offers Try now', (tester) async {
      var tries = 0;
      await pumpPart(
        tester,
        Band(fresh(Freshness.longGone, reason: reason, onTryNow: () => tries++)!),
      );
      expect(bandText(tester), contains(sentence));
      expect(bandText(tester), contains(Words.losingThisScreen));
      await tester.tap(find.text(Words.tryNow));
      expect(tries, 1);
    });
  });

  testWidgets('long gone on the station PC points to the safe board', (tester) async {
    await pumpPart(
      tester,
      Band(fresh(
        Freshness.longGone,
        reason: NotLiveReason.notSending,
        pc: 'http://127.0.0.1:8787/',
      )!),
    );
    expect(bandText(tester), contains(Words.onStationPc('http://127.0.0.1:8787/')));
  });

  testWidgets('starting: says Aired is starting, and still the reassurance', (tester) async {
    await pumpPart(tester, Band(fresh(Freshness.starting)!));
    expect(bandText(tester), '${Words.starting} ${Words.losingThisScreen}');
  });

  testWidgets('live assist and remote on air: blue, a dot', (tester) async {
    await pumpPart(tester, const Band(BandSpec.liveAssist()));
    expect(find.text(Words.bandLiveAssist), findsOneWidget);
    await pumpPart(tester, Band(BandSpec.remoteOnAir('Sam (phone)')));
    expect(find.text('REMOTE ON AIR — Sam (phone).'), findsOneWidget);
    expect(tester.widget<ShapeMark>(find.byType(ShapeMark)).shape, AiredShape.dot);
  });

  testWidgets('a band is announced to a screen reader when it appears', (tester) async {
    await pumpPart(tester, const Band(BandSpec.stopped()));
    final data = tester.getSemantics(bandNode()).getSemanticsData();
    expect(data.flagsCollection.isLiveRegion, isTrue);
    expect(data.label, Words.bandStopped);
  });

  testWidgets('a band is as wide as the screen', (tester) async {
    await tester.binding.setSurfaceSize(const Size(700, 400));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await tester.pumpWidget(
      WidgetsApp(
        color: const Color(0xFF000000),
        builder: (context, _) => AiredTheme(
          look: AiredLook.of(AiredLookKind.dark),
          child: const Column(children: [TopBand(bands: [BandSpec.stopped()])]),
        ),
      ),
    );
    expect(tester.getSize(find.byType(Band)).width, 700);
  });

  group('the summary line', () {
    final cases = <String, AiredShape>{
      'green': AiredShape.tick,
      'amber': AiredShape.diamond,
      'red': AiredShape.triangle,
      'purple': AiredShape.diamond,
    };
    cases.forEach((colour, shape) {
      testWidgets("$colour: Aired's own sentence, with a shape", (tester) async {
        await pumpPart(
          tester,
          SummaryLine(summary: Summary(colour: colour, text: 'ON AIR — sample')),
        );
        expect(find.text('ON AIR — sample'), findsOneWidget);
        expect(tester.widget<ShapeMark>(find.byType(ShapeMark)).shape, shape);
        expect(tester.getSemantics(find.byType(SummaryLine)).getSemanticsData().label,
            'ON AIR — sample');
      });
    });

    testWidgets('not live: it never repeats an old "everything is normal"', (tester) async {
      await pumpPart(
        tester,
        const SummaryLine(
          summary: Summary(colour: 'green', text: 'ON AIR — everything is normal'),
          live: false,
        ),
      );
      expect(find.text(Words.summaryNotConnected), findsOneWidget);
      expect(find.text('ON AIR — everything is normal'), findsNothing);
      expect(tester.widget<ShapeMark>(find.byType(ShapeMark)).shape, AiredShape.ring);
    });
  });

  group('things to look at while not live', () {
    testWidgets('greyed, still there, and headed "as of"', (tester) async {
      await pumpPart(
        tester,
        const AsOf(greyed: true, time: '3:13:52 pm', child: Text('Blue Sky Morning')),
      );
      expect(find.text('as of 3:13:52 pm'), findsOneWidget);
      expect(find.text('Blue Sky Morning'), findsOneWidget);
      expect(find.byType(Greyscale), findsOneWidget);
    });
    testWidgets('live: just the thing itself', (tester) async {
      await pumpPart(
        tester,
        const AsOf(greyed: false, time: '3:13:52 pm', child: Text('Blue Sky Morning')),
      );
      expect(find.textContaining('as of'), findsNothing);
      expect(find.byType(Greyscale), findsNothing);
    });
  });
}
