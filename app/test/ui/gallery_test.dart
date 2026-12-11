import 'package:aired_app/ui/gallery.dart';
import 'package:aired_app/ui/parts/alarm_card.dart';
import 'package:aired_app/ui/parts/bands.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/controls_off.dart';
import 'package:aired_app/ui/parts/countdown.dart';
import 'package:aired_app/ui/parts/hold_to_confirm.dart';
import 'package:aired_app/ui/parts/level_meter.dart';
import 'package:aired_app/ui/parts/summary_line.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

Future<void> pumpGallery(WidgetTester tester, Widget home) async {
  await tester.binding.setSurfaceSize(const Size(800, 20000));
  addTearDown(() => tester.binding.setSurfaceSize(null));
  await tester.pumpWidget(
    WidgetsApp(color: const Color(0xFF000000), builder: (context, _) => home),
  );
}

void main() {
  testWidgets('the gallery shows every part', (tester) async {
    await pumpGallery(tester, const AiredGallery());
    for (final type in [
      BigButton,
      HoldToConfirmButton,
      LevelMeter,
      Countdown,
      AlarmCard,
      Band,
      SummaryLine,
      ControlsLine,
      AsOf,
    ]) {
      expect(find.byType(type), findsWidgets, reason: '$type');
    }
    for (final s in gallerySections) {
      expect(find.text(s.title), findsOneWidget);
    }
    expect(gallerySections.map((s) => s.id).toSet().length, gallerySections.length);
  });

  testWidgets('its switches change the look, the colour and the text size', (tester) async {
    await pumpGallery(tester, const AiredGallery());
    AiredLook look() => AiredTheme.of(tester.element(find.byType(AlarmCard).first));
    expect(look().kind, AiredLookKind.dark);
    await tester.tap(find.text('daylight'));
    await tester.pump();
    expect(look().kind, AiredLookKind.daylight);
    await tester.tap(find.text('light'));
    await tester.pump();
    expect(look().kind, AiredLookKind.light);

    expect(find.byType(Greyscale), findsOneWidget, reason: 'only the "as of" sample');
    await tester.tap(find.text('greyscale'));
    await tester.pump();
    expect(find.byType(Greyscale), findsNWidgets(2));

    final before = tester.getSize(find.text('SKIP THIS').first).height;
    await tester.tap(find.text('double text size'));
    await tester.pump();
    expect(tester.getSize(find.text('SKIP THIS').first).height, closeTo(before * 2, 0.5));
    expect(tester.takeException(), isNull);

    await tester.tap(find.text('phone sizes'));
    await tester.pump();
    expect(look().phone, isTrue);
  });

  testWidgets('pressing a sample button only writes what was pressed', (tester) async {
    await pumpGallery(tester, const AiredGallery());
    expect(find.text('Nothing pressed yet.'), findsOneWidget);
    await tester.tap(find.text('START NEXT'));
    await tester.pump();
    expect(find.text('Pressed: Start next'), findsOneWidget);
  });

  testWidgets('the door: a debug build shows a link over the screen, and a way back',
      (tester) async {
    await pumpGallery(tester, const GalleryDoor(child: Text('the placeholder')));
    expect(find.text('the placeholder'), findsOneWidget);
    await tester.tap(find.textContaining('Parts gallery'));
    await tester.pump();
    expect(find.text('the placeholder'), findsNothing);
    expect(find.byType(AiredGallery), findsOneWidget);
    await tester.tap(find.text('Back'));
    await tester.pump();
    expect(find.text('the placeholder'), findsOneWidget);
  });
}
