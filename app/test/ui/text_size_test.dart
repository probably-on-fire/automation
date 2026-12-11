// Text at double size must not overflow or lose a control (design 15). Every part, in every
// state the gallery shows, is laid out at double size on a narrow phone and a wider screen;
// Flutter reports any overflow as an error, which fails the test.

import 'package:aired_app/ui/gallery.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import '../core/fakes.dart';
import 'support.dart';

void main() {
  for (final section in gallerySections) {
    for (final width in [320.0, 480.0, 900.0]) {
      for (final scale in [1.0, 2.0, 3.5]) {
        testWidgets('${section.id}: text ×$scale at $width wide does not overflow',
            (tester) async {
          final clock = FakeClock();
          await pumpPart(
            tester,
            Builder(
              builder: (context) =>
                  section.build(context, GalleryActions(say: (_) {}, clock: clock)),
            ),
            textScale: scale,
            width: width,
            phone: width < 400,
          );
          expect(tester.takeException(), isNull);
          // Nothing is wider than the screen, and nothing has been squeezed to no size.
          final box = tester.getSize(find.byKey(shotKey));
          expect(box.width, lessThanOrEqualTo(width));
          for (final e in find.byType(Text).evaluate()) {
            final size = e.size!;
            expect(size.width, greaterThan(0));
            expect(size.height, greaterThan(0));
          }
          // No line of text is cut off.
          for (final p in tester.renderObjectList<RenderParagraph>(find.byType(RichText))) {
            // (A line cap that ends in "…" is the one cut that is meant.)
            if (p.overflow != TextOverflow.ellipsis) {
              expect(p.didExceedMaxLines, isFalse, reason: p.text.toPlainText());
            }
            if (!p.softWrap) {
              expect(p.getMaxIntrinsicWidth(double.infinity),
                  lessThanOrEqualTo(p.size.width + 0.5),
                  reason: p.text.toPlainText());
            }
          }
          // No control lost its smallest size.
          final target = AiredTheme.of(tester.element(find.byKey(shotKey))).target;
          for (final e in find.byType(ButtonBox).evaluate()) {
            expect(e.size!.height, greaterThanOrEqualTo(target));
            expect(e.size!.width, greaterThanOrEqualTo(target));
          }
        });
      }
    }
  }

  testWidgets('text really is twice the size at ×2, and no bigger at ×3.5', (tester) async {
    Future<double> labelHeight(double scale) async {
      await pumpPart(
        tester,
        BigButton(control: alwaysOn, label: 'STOP', onPressed: () {}),
        textScale: scale,
      );
      return tester.getSize(find.text('STOP')).height;
    }

    final one = await labelHeight(1);
    final two = await labelHeight(2);
    final more = await labelHeight(3.5);
    expect(two, closeTo(one * 2, 0.5));
    expect(more, two);
  });
}
