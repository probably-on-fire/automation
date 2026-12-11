import 'package:flutter/widgets.dart';

import '../../core/live/screen_rules.dart';
import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'shape_mark.dart';

/// The line beside a group of controls that says why they are off, or that a safe control
/// is still on while the display is not live (design 9.2). It shows nothing when the
/// staleness state has nothing to say.
class ControlsLine extends StatelessWidget {
  const ControlsLine(this.control, {super.key});

  /// From the app core's `controlState(...)`.
  final ControlState control;

  @override
  Widget build(BuildContext context) {
    final line = control.line;
    if (line == null) return const SizedBox.shrink();
    final look = AiredTheme.of(context);
    return Semantics(
      container: true,
      liveRegion: true,
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 3),
            child: ShapeMark(
              control.enabled ? AiredShape.ring : AiredShape.cross,
              colour: look.colours.text,
              size: 14,
            ),
          ),
          SizedBox(width: look.gap * 0.5),
          Expanded(child: Text(line, style: look.small.copyWith(color: look.colours.text))),
        ],
      ),
    );
  }
}

/// Things to look at while the display is not live: still readable, greyed, and headed
/// "as of <time>" (design 9.2). When [greyed] is false it is just its child.
class AsOf extends StatelessWidget {
  const AsOf({super.key, required this.greyed, required this.child, this.time});

  /// `DisplayRules.greyed` from the app core.
  final bool greyed;

  /// The station time the picture was made, in words; no heading when null.
  final String? time;
  final Widget child;

  /// How much of the greyed thing shows through. Chosen so the look's less important text
  /// is still at least 4.5 to 1 on the page and on cards in every look
  /// (`test/ui/theme_test.dart` works it out).
  static const double opacity = 0.86;

  @override
  Widget build(BuildContext context) {
    if (!greyed) return child;
    final look = AiredTheme.of(context);
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (time != null)
          Row(
            children: [
              ShapeMark(AiredShape.ring, colour: look.colours.text, size: 14),
              SizedBox(width: look.gap * 0.5),
              Expanded(
                child: Text(
                  Words.asOf(time!),
                  style: look.small.copyWith(color: look.colours.text),
                ),
              ),
            ],
          ),
        Greyscale(child: Opacity(opacity: opacity, child: child)),
      ],
    );
  }
}
