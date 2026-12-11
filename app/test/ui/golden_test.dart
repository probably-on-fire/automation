// Golden pictures: every part (each with all its states, as the gallery shows them) in the
// dark, light and daylight looks, in greyscale, and at double text size.
//
// They are drawn with Flutter's test font, where every letter is a plain box, at a fixed
// width, so they are the same on every run on this machine. They show layout, shape,
// spacing and contrast, not lettering; to read the words, open the gallery
// (lib/ui/gallery.dart).
//
// After a deliberate change to how a part looks:
//
//     flutter test --update-goldens test/ui/golden_test.dart
//
// and look at the changed pictures in test/ui/goldens/ before committing them.

import 'package:aired_app/ui/gallery.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import '../core/fakes.dart';
import 'support.dart';

class Variant {
  const Variant(this.name, this.kind, {this.grey = false, this.textScale = 1});
  final String name;
  final AiredLookKind kind;
  final bool grey;
  final double textScale;
}

const List<Variant> variants = [
  Variant('dark', AiredLookKind.dark),
  Variant('light', AiredLookKind.light),
  Variant('daylight', AiredLookKind.daylight),
  Variant('greyscale', AiredLookKind.dark, grey: true),
  Variant('double_text', AiredLookKind.dark, textScale: 2),
];

void main() {
  for (final section in gallerySections) {
    for (final v in variants) {
      testWidgets('${section.id} in ${v.name}', (tester) async {
        final clock = FakeClock();
        await pumpPart(
          tester,
          Builder(
            builder: (context) =>
                section.build(context, GalleryActions(say: (_) {}, clock: clock)),
          ),
          kind: v.kind,
          grey: v.grey,
          textScale: v.textScale,
          width: 420,
        );
        TestGesture? held;
        if (section.id == 'hold_to_confirm') {
          // The first control is shown part-way through a hold.
          held = await tester.startGesture(tester.getCenter(find.byType(ButtonBox).first));
          clock.advanceMs(600);
          await tester.pump(const Duration(milliseconds: 600));
        }
        await expectLater(
          find.byKey(shotKey),
          matchesGoldenFile('goldens/${section.id}.${v.name}.png'),
        );
        await held?.up();
      });
    }
  }
}
