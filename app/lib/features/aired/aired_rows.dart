import 'package:flutter/widgets.dart';

import '../../core/models/aired.dart';
import '../../ui/parts/shape_mark.dart';
import '../../ui/theme/aired_theme.dart';
import '../../words/words.dart';
import '../board/board_view.dart';
import '../board/board_words.dart';

/// How a row of what aired ended, in the words every screen uses (contract 14). A row with
/// `aired` false is DID NOT AIR whatever `ended` says; an unknown word is shown as it is.
String endedWords(AiredItemRow row) {
  if (!row.aired) {
    return row.ended == 'covered' ? BoardWords.endedCovered : BoardWords.endedNotAired; // not shown
  }
  return switch (row.ended) {
    'complete' => BoardWords.endedComplete, // not shown
    'cut' => BoardWords.endedCut, // not shown
    'skipped' => BoardWords.endedSkipped, // not shown
    'dropped' => BoardWords.endedDropped, // not shown
    'not_aired' => BoardWords.endedNotAired, // not shown
    'covered' => BoardWords.endedCovered, // not shown
    final other => other,
  };
}

/// Whether a row is one of the "problems": it did not air, or it is a gap in the record.
bool isProblem(AiredRow row) => switch (row) {
      AiredItemRow(:final aired) => !aired,
      AiredGap() => true,
      AiredLiveRow() => false,
    };

/// What a row of what aired is called: its title, or for fill and stand-ins what it was.
String airedTitle(AiredItemRow row) {
  final title = row.title;
  if (title != null && title.isNotEmpty) {
    final artist = row.artist;
    return artist == null || artist.isEmpty ? title : BoardWords.titleAndArtist(title, artist);
  }
  return switch (row.playedAs) {
    'fill' => BoardWords.fill, // not shown
    _ => row.itemId,
  };
}

/// One item that aired (or did not): when, what, and how it ended, in words. DID NOT AIR
/// also has a cross, because this record becomes proof of play.
class AiredItemLine extends StatelessWidget {
  const AiredItemLine({super.key, required this.row, required this.zone});

  final AiredItemRow row;

  /// The station's own offset from UTC.
  final Duration zone;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final kind = switch (row.playedAs) {
      'fill' => BoardWords.playedFill, // not shown
      'stand_in' => BoardWords.playedStandIn, // not shown
      _ => row.kind,
    };
    final ended = endedWords(row);
    return Padding(
      padding: EdgeInsets.only(bottom: look.gap * 0.75),
      child: MergeSemantics(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Wrap(
              spacing: look.gap,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Text(
                  stationClock(row.start.instant, zone, seconds: true),
                  style: look.body.copyWith(fontFeatures: const [FontFeature.tabularFigures()]),
                ),
                Text(airedTitle(row), style: look.body.copyWith(fontWeight: FontWeight.w700)),
                if (kind != null) Text(kind, style: look.small),
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    if (!row.aired) ...[
                      ShapeMark(AiredShape.cross, colour: c.text, size: 14),
                      SizedBox(width: look.gap * 0.5),
                    ],
                    Flexible(child: Text(ended, style: look.state.copyWith(fontSize: 16))),
                  ],
                ),
              ],
            ),
            if (row.faults.isNotEmpty)
              Text(BoardWords.faults(row.faults.join(Words.pause)), style: look.small),
          ],
        ),
      ),
    );
  }
}
