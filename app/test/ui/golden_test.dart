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

import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/ui/gallery.dart';
import 'package:aired_app/ui/parts/big_button.dart';
import 'package:aired_app/ui/parts/hold_to_confirm.dart';
import 'package:aired_app/ui/theme/aired_theme.dart';
import 'package:aired_app/words/words.dart';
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

  // Two states the gallery cannot hold still by itself: a control in keyboard focus, and
  // the question a hold-to-confirm asks a keyboard or a screen reader.
  for (final v in variants) {
    testWidgets('focused in ${v.name}', (tester) async {
      await pumpPart(
        tester,
        Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            BigButton(
              label: 'STOP CARTS',
              kind: BigButtonKind.danger,
              control: AiredControl.skip, level: Freshness.live,
              autofocus: true,
              onPressed: () {},
            ),
            const SizedBox(height: 12),
            BigButton(
              label: 'STOP CARTS',
              kind: BigButtonKind.danger,
              control: AiredControl.skip, level: Freshness.live,
              onPressed: () {},
            ),
          ],
        ),
        kind: v.kind,
        grey: v.grey,
        textScale: v.textScale,
        width: 420,
      );
      await tester.pump();
      expect(tester.widget<ButtonBox>(find.byType(ButtonBox).first).focused, isTrue);
      await expectLater(find.byKey(shotKey), matchesGoldenFile('goldens/focused.${v.name}.png'));
    });

    testWidgets('hold_question in ${v.name}', (tester) async {
      await pumpPart(
        tester,
        HoldToConfirmButton(
          label: 'STOP',
          sentence: stopSentence,
          action: 'stop',
          control: AiredControl.stop,
          level: Freshness.live,
          clock: FakeClock(),
          onConfirmed: () {},
        ),
        kind: v.kind,
        grey: v.grey,
        textScale: v.textScale,
        width: 420,
      );
      tester.semantics.tap(find.semantics.byLabel(RegExp('^STOP')));
      await tester.pump();
      await tester.pump();
      await tester.pump();
      expect(find.text(Words.no), findsOneWidget);
      await expectLater(
        find.byKey(shotKey),
        matchesGoldenFile('goldens/hold_question.${v.name}.png'),
      );
    });
  }
}
