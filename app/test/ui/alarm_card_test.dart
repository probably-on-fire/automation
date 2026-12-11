import 'package:aired_app/core/time/station_time.dart';
import 'package:aired_app/ui/parts/alarm_card.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/shape_mark.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

import 'support.dart';

const Duration zone = Duration(hours: -5);
final StationTime now = StationTime.tryParse('2026-12-11T20:14:07.25Z')!;

AiredShape headShape(WidgetTester tester) =>
    tester.widget<ShapeMark>(find.byType(ShapeMark).first).shape;

void main() {
  testWidgets('urgent: the level in a word and a shape, since when, and three sentences '
      "in Aired's own words", (tester) async {
    final alarm = exampleAlarms('alarms.active.three-parts').first;
    await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: alarm, zone: zone, now: now));
    expect(find.text(Words.alarmUrgent), findsOneWidget);
    expect(headShape(tester), AiredShape.triangle);
    expect(find.text('since 3:12 pm (2 min)'), findsOneWidget);
    expect(find.text(Words.alarmHappened), findsOneWidget);
    expect(find.text(alarm.happened!), findsOneWidget);
    expect(find.text(Words.alarmDoing), findsOneWidget);
    expect(find.text(alarm.doing!), findsOneWidget);
    expect(find.text(Words.alarmTodo), findsOneWidget);
    expect(find.text(alarm.todo!), findsOneWidget);
    // Nothing else on first sight: not the joined text, not the key.
    expect(find.text(alarm.text), findsNothing);
    expect(find.textContaining(alarm.key), findsNothing);
  });

  testWidgets('warning: its own word and its own shape', (tester) async {
    final alarm = exampleAlarms('alarms.active.three-parts')[1];
    await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: alarm, zone: zone, now: now));
    expect(find.text(Words.alarmWarning), findsOneWidget);
    expect(find.text(Words.alarmUrgent), findsNothing);
    expect(headShape(tester), AiredShape.diamond);
  });

  testWidgets('seen: says who and when, and no longer offers the button', (tester) async {
    final alarm = exampleAlarms('alarms.active.three-parts')[1];
    await pumpPart(
      tester,
      AlarmCard(seenControl: alwaysOn, alarm: alarm, zone: zone, now: now, onSeen: () {}, onDetails: () {}),
    );
    expect(find.text('Seen by Sam (Studio tablet), 3:13 pm'), findsOneWidget);
    expect(find.text(Words.alarmSeenButton), findsNothing);
    expect(find.text(Words.alarmDetailsButton), findsOneWidget);
  });

  testWidgets('the fallback alarm, where what to do is "Nothing yet"', (tester) async {
    final alarm = exampleAlarm('alarm.on-fallback');
    await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: alarm, zone: zone, now: now));
    expect(find.text(alarm.todo!), findsOneWidget);
    expect(alarm.todo, startsWith('Nothing yet.'));
  });

  for (final name in ['alarm.unknown-key', 'alarm.as-built.silence']) {
    testWidgets('no parts ($name): the one sentence, no "doing", and the standing advice',
        (tester) async {
      final alarm = exampleAlarm(name);
      await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: alarm, zone: zone, now: now));
      expect(find.text(alarm.text), findsOneWidget);
      expect(find.text(Words.alarmHappened), findsOneWidget);
      expect(find.text(Words.alarmDoing), findsNothing);
      expect(find.text(Words.alarmTodo), findsOneWidget);
      expect(find.text(Words.alarmNoPartsTodo(null)), findsOneWidget);
    });
  }

  testWidgets('no parts, with a contact: names who to call', (tester) async {
    await pumpPart(
      tester,
      AlarmCard(seenControl: alwaysOn, 
        alarm: exampleAlarm('alarm.unknown-key'),
        zone: zone,
        contact: 'Pat, 555-0142',
      ),
    );
    expect(find.textContaining('call Pat, 555-0142.'), findsOneWidget);
  });

  testWidgets('an "info" alarm is a note, not a warning', (tester) async {
    final alarm = exampleAlarms('alarms.active.three-parts').first;
    final info = AlarmCard(seenControl: alwaysOn, 
      alarm: exampleAlarmWithSeverity(alarm.key, 'info'),
      zone: zone,
    );
    await pumpPart(tester, info);
    expect(find.text(Words.alarmInfo), findsOneWidget);
    expect(headShape(tester), AiredShape.dot);
  });

  testWidgets('a severity word this app does not know is shown as WARNING', (tester) async {
    await pumpPart(
      tester,
      AlarmCard(seenControl: alwaysOn, alarm: exampleAlarmWithSeverity('silence', 'catastrophic'), zone: zone),
    );
    expect(find.text(Words.alarmWarning), findsOneWidget);
  });

  testWidgets('without the time now it says since when and no length', (tester) async {
    await pumpPart(
      tester,
      AlarmCard(seenControl: alwaysOn, alarm: exampleAlarm('alarm.silence'), zone: zone),
    );
    expect(find.text('since 3:12 pm'), findsOneWidget);
  });

  testWidgets('it says how many times when more than once', (tester) async {
    final json = Map<String, Object?>.of(
        example('alarm.silence')['alarm']! as Map<String, Object?>);
    json['count'] = 4;
    await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: alarmFrom(json), zone: zone));
    expect(find.text(Words.alarmCount(4)), findsOneWidget);
  });

  testWidgets('the three buttons each do their one thing, once', (tester) async {
    final pressed = <String>[];
    await pumpPart(
      tester,
      AlarmCard(seenControl: alwaysOn, 
        alarm: exampleAlarm('alarm.silence'),
        zone: zone,
        now: now,
        onSeen: () => pressed.add('seen'),
        onAsk: () => pressed.add('ask'),
        onDetails: () => pressed.add('details'),
      ),
    );
    await tester.tap(find.text(Words.alarmSeenButton));
    await tester.tap(find.text(Words.alarmAskButton));
    await tester.tap(find.text(Words.alarmDetailsButton));
    expect(pressed, ['seen', 'ask', 'details']);
  });

  testWidgets('buttons this screen may not use are not shown', (tester) async {
    await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: exampleAlarm('alarm.silence'), zone: zone));
    expect(find.text(Words.alarmSeenButton), findsNothing);
    expect(find.text(Words.alarmAskButton), findsNothing);
    expect(find.text(Words.alarmDetailsButton), findsNothing);
  });

  testWidgets('"I\'ve seen this" is inert while Aired has not answered', (tester) async {
    var seen = 0;
    await pumpPart(
      tester,
      AlarmCard(seenControl: alwaysOn, 
        alarm: exampleAlarm('alarm.silence'),
        zone: zone,
        onSeen: () => seen++,
        seenWaiting: true,
      ),
    );
    await tester.tap(find.text(Words.alarmSeenButton));
    expect(seen, 0);
    expect(find.text(Words.sending), findsOneWidget);
  });

  testWidgets('a screen reader hears the level, each heading with its sentence, in order',
      (tester) async {
    final alarm = exampleAlarm('alarm.silence');
    await pumpPart(tester, AlarmCard(seenControl: alwaysOn, alarm: alarm, zone: zone, now: now));
    final said = spoken(tester);
    final level = said.indexOf('${Words.alarmUrgent}, since');
    final happened = said.indexOf('${Words.alarmHappened}\n${alarm.happened}');
    final doing = said.indexOf('${Words.alarmDoing}\n${alarm.doing}');
    final todo = said.indexOf('${Words.alarmTodo}\n${alarm.todo}');
    expect(level, greaterThanOrEqualTo(0), reason: said);
    expect(happened, greaterThan(level), reason: said);
    expect(doing, greaterThan(happened), reason: said);
    expect(todo, greaterThan(doing), reason: said);
  });
}
