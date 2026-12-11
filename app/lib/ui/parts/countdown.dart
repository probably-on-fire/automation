import 'package:flutter/widgets.dart';

import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'shape_mark.dart';

/// The countdown to the next item that must start on time: "the number a board operator
/// lives by" (design 8.1).
///
/// It draws the time it is given; the screen works the time out from Aired's own clock and
/// gives a new one each second. When the display is not live the screen passes
/// [stoppedAsOf]: the figures stay, with a ring and "Stopped: this was right at <time>", so
/// a stopped countdown can never be taken for a running one. When the display has been gone
/// a long time the screen removes the countdown altogether.
class Countdown extends StatelessWidget {
  const Countdown({
    super.key,
    required this.remaining,
    this.what,
    this.stoppedAsOf,
    this.figureSize,
  });

  /// Time left; null when no timed item is coming. Zero or less shows **DUE NOW**.
  final Duration? remaining;

  /// What it counts down to: "News at 4:00 pm".
  final String? what;

  /// The station time the figures were last right, when the countdown is not running.
  final String? stoppedAsOf;

  /// The size of the figures before the device's text size; the look's own when null. A
  /// wide or wall layout passes one fifteenth of the screen's height or more (design 15).
  final double? figureSize;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final left = remaining;
    final stopped = stoppedAsOf != null;
    // At or past its time it says so in words: figures stuck at 0:00 would look the same
    // as "starting this second".
    final due = left != null && left <= Duration.zero;
    final figures = left == null
        ? Words.countdownNoFigure
        : due
            ? Words.countdownDue
            : Words.clockDuration(left);
    final spoken = left == null
        ? Words.countdownNone
        : [
            if (due) ...[Words.countdownDue, ?what] else Words.countdownSpoken(left, what),
            if (stopped) Words.countdownStopped(stoppedAsOf!),
          ].join(Words.pause);
    var figure = look.figure;
    if (figureSize != null) figure = figure.copyWith(fontSize: figureSize);
    if (stopped) figure = figure.copyWith(color: c.muted);

    return Semantics(
      container: true,
      label: Words.countdownTitle,
      value: spoken,
      excludeSemantics: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(Words.countdownTitle, style: look.heading),
          // The figures shrink to fit rather than clip when the text size is large.
          FittedBox(
            fit: BoxFit.scaleDown,
            alignment: Alignment.centerLeft,
            child: Text(figures, style: figure, maxLines: 1, softWrap: false),
          ),
          if (left == null)
            Text(Words.countdownNone, style: look.body)
          else if (what != null)
            Text(what!, style: look.body, maxLines: 2, overflow: TextOverflow.ellipsis),
          if (stopped)
            Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Padding(
                  padding: const EdgeInsets.only(top: 3),
                  child: ShapeMark(AiredShape.ring, colour: c.text, size: 14),
                ),
                SizedBox(width: look.gap * 0.5),
                Expanded(
                  child: Text(
                    Words.countdownStopped(stoppedAsOf!),
                    style: look.small.copyWith(color: c.text),
                  ),
                ),
              ],
            ),
        ],
      ),
    );
  }
}
