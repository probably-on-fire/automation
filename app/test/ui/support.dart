// What every test of the parts shares: a host that gives a part its look, a fixed width and
// a text size, and readers for the example files.

import 'dart:convert';
import 'dart:io';

import 'package:aired_app/core/models/alarm.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:flutter/semantics.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

export 'dart:ui' show SemanticsAction, Tristate;

const Key shotKey = Key('shot');

/// Puts [child] on a surface [width] wide, top left, as tall as it needs, inside the look, with the device's text size set to [textScale].
Future<void> pumpPart(
  WidgetTester tester,
  Widget child, {
  AiredLookKind kind = AiredLookKind.dark,
  double textScale = 1,
  bool grey = false,
  bool phone = false,
  double width = 480,
  double height = 6000,
}) async {
  await tester.binding.setSurfaceSize(Size(width, height));
  addTearDown(() => tester.binding.setSurfaceSize(null));
  final look = AiredLook.of(kind, phone: phone);
  Widget inner = ColoredBox(
    color: look.colours.page,
    child: Padding(padding: const EdgeInsets.all(16), child: child),
  );
  if (grey) inner = Greyscale(child: inner);
  final Widget part = AiredTheme(
    look: look,
    child: Align(
      alignment: Alignment.topLeft,
      // The scroll view lets the part be as tall as it needs and no taller.
      child: SingleChildScrollView(
        child: RepaintBoundary(key: shotKey, child: inner),
      ),
    ),
  );
  await tester.pumpWidget(
    WidgetsApp(
      color: const Color(0xFF000000),
      builder: (context, _) => MediaQuery(
        data: MediaQuery.of(context).copyWith(textScaler: TextScaler.linear(textScale)),
        child: part,
      ),
    ),
  );
}

Map<String, Object?> example(String name) =>
    jsonDecode(File('../api-examples/$name.json').readAsStringSync()) as Map<String, Object?>;

/// The alarm of a one-alarm example file (`alarm.silence`).
Alarm exampleAlarm(String name) => Alarm.fromJson(example(name)['alarm']);

Alarm alarmFrom(Map<String, Object?> json) => Alarm.fromJson(json);

/// The `alarm.silence` example with another key and severity word.
Alarm exampleAlarmWithSeverity(String key, String severity) {
  final json = Map<String, Object?>.of(example('alarm.silence')['alarm']! as Map<String, Object?>);
  json['key'] = key;
  json['severity'] = severity;
  return Alarm.fromJson(json);
}

/// The alarms of a list example (`alarms.active.three-parts`).
List<Alarm> exampleAlarms(String name) {
  final response = example(name)['response']! as Map<String, Object?>;
  return alarmsFromJson(response['body']);
}

/// Every label, value and hint a screen reader would be given, joined.
String spoken(WidgetTester tester) {
  final out = StringBuffer();
  void visit(SemanticsNode node) {
    final d = node.getSemanticsData();
    out.writeln('${d.label} | ${d.value} | ${d.hint}');
    node.visitChildren((child) {
      visit(child);
      return true;
    });
  }

  visit(tester.binding.renderViews.first.owner!.semanticsOwner!.rootSemanticsNode!);
  return out.toString();
}
