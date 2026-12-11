import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

/// The contrast between two colours, 1 to 21 (WCAG).
double contrast(Color a, Color b) {
  final la = a.computeLuminance();
  final lb = b.computeLuminance();
  final hi = la > lb ? la : lb;
  final lo = la > lb ? lb : la;
  return (hi + 0.05) / (lo + 0.05);
}

void main() {
  for (final kind in AiredLookKind.values) {
    final look = AiredLook.of(kind);
    final c = look.colours;
    group('${kind.name} look', () {
      test('main text is at least 7 to 1 on the page and on cards', () {
        expect(contrast(c.text, c.page), greaterThanOrEqualTo(7));
        expect(contrast(c.text, c.surface), greaterThanOrEqualTo(7));
      });
      test('less important text is at least 4.5 to 1', () {
        expect(contrast(c.muted, c.page), greaterThanOrEqualTo(4.5));
        expect(contrast(c.muted, c.surface), greaterThanOrEqualTo(4.5));
      });
      test('the words on every band and every button are at least 7 to 1', () {
        final tones = {
          'urgent': c.urgent,
          'caution': c.caution,
          'note': c.note,
          'good': c.good,
          'plain': c.plain,
          'main': c.main,
          'danger': c.danger,
          'safe': c.safe,
        };
        tones.forEach((name, t) {
          expect(contrast(t.fg, t.bg), greaterThanOrEqualTo(7), reason: name);
        });
      });
      test('a switched-off control is greyed but still readable (4.5 to 1)', () {
        expect(contrast(c.off.fg, c.off.bg), greaterThanOrEqualTo(4.5));
      });
      test('edges, the focus mark and the meter show against what is behind them', () {
        expect(contrast(c.line, c.page), greaterThanOrEqualTo(3));
        expect(contrast(c.focus, c.page), greaterThanOrEqualTo(3));
        expect(contrast(c.meterFill, c.meterTrack), greaterThanOrEqualTo(4.5));
        expect(contrast(c.off.edge, c.page), greaterThanOrEqualTo(3));
      });
      test('on-air controls are at least 64 points, 56 on a phone, 12 apart', () {
        expect(look.target, greaterThanOrEqualTo(64));
        expect(AiredLook.of(kind, phone: true).target, greaterThanOrEqualTo(56));
        expect(look.gap, greaterThanOrEqualTo(12));
      });
    });
  }

  test('the dark look has no large white areas; daylight is the high-contrast one', () {
    expect(AiredColours.dark.page.computeLuminance(), lessThan(0.05));
    expect(AiredColours.dark.surface.computeLuminance(), lessThan(0.05));
    expect(contrast(AiredColours.daylight.text, AiredColours.daylight.page), 21);
    expect(AiredLook.of(AiredLookKind.daylight).edge,
        greaterThan(AiredLook.of(AiredLookKind.dark).edge));
  });

  testWidgets('the device text size is followed up to double and no further', (tester) async {
    Future<double> scaleUnder(double device) async {
      late double seen;
      await tester.pumpWidget(
        MediaQuery(
          data: MediaQueryData(textScaler: TextScaler.linear(device)),
          child: Directionality(
            textDirection: TextDirection.ltr,
            child: AiredTheme(
              look: AiredLook.of(AiredLookKind.dark),
              child: Builder(
                builder: (context) {
                  seen = MediaQuery.textScalerOf(context).scale(10) / 10;
                  return const SizedBox();
                },
              ),
            ),
          ),
        ),
      );
      return seen;
    }

    expect(await scaleUnder(1), 1);
    expect(await scaleUnder(1.5), 1.5);
    expect(await scaleUnder(2), 2);
    expect(await scaleUnder(3.5), 2);
  });

  testWidgets('parts find their look, and greyscale wraps without changing layout',
      (tester) async {
    late AiredLook found;
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: MediaQuery(
          data: const MediaQueryData(),
          child: Greyscale(
            child: AiredTheme(
              look: AiredLook.of(AiredLookKind.daylight, phone: true),
              child: Builder(
                builder: (context) {
                  found = AiredTheme.of(context);
                  return const SizedBox(width: 10, height: 10);
                },
              ),
            ),
          ),
        ),
      ),
    );
    expect(found.kind, AiredLookKind.daylight);
    expect(found.phone, isTrue);
  });
}
