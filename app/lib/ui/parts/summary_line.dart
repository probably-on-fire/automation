import 'package:flutter/widgets.dart';

import '../../core/models/status.dart';
import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'shape_mark.dart';

/// The one summary sentence about the station (contract 11.1): Aired's own `summary.text`,
/// with a shape and colour for its `summary.colour`. While the display is not live it says
/// "Not connected to Aired — showing the last thing known" instead, in grey with a ring.
class SummaryLine extends StatelessWidget {
  const SummaryLine({super.key, required this.summary, this.live = true});

  /// From the status, or made by the screen with the contract's rule when Aired sent none.
  final Summary summary;
  final bool live;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final (Tone tone, AiredShape shape) = !live
        ? (c.off, AiredShape.ring)
        : switch (summary.colour) {
            'green' => (c.good, AiredShape.tick), // not shown
            'red' => (c.urgent, AiredShape.triangle), // not shown
            // Amber, and any colour this app has not heard of.
            _ => (c.caution, AiredShape.diamond),
          };
    final text = live ? summary.text : Words.summaryNotConnected;
    return Semantics(
      container: true,
      liveRegion: true,
      label: text,
      excludeSemantics: true,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: tone.bg,
          border: Border.all(color: tone.edge, width: look.edge),
          borderRadius: BorderRadius.circular(look.radius),
        ),
        child: Padding(
          padding: EdgeInsets.symmetric(horizontal: look.pad, vertical: look.gap),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Padding(
                padding: const EdgeInsets.only(top: 3),
                child: ShapeMark(shape, colour: tone.fg),
              ),
              SizedBox(width: look.gap),
              Expanded(child: Text(text, style: look.state.copyWith(color: tone.fg))),
            ],
          ),
        ),
      ),
    );
  }
}
