import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'shape_mark.dart';

/// What a level is, in a word (design 8.1).
enum LevelWord { unknown, silent, quiet, ok, tooLoud }

/// The lines between the words, in dBFS. They start from the built-in page's figures
/// (design 17 leaves them to the builder): under −18 is quiet, over −6 is too loud, and
/// −60 or less is silence.
const double levelSilentAtOrUnder = -60;
const double levelQuietUnder = -18;
const double levelTooLoudOver = -6;

/// The word for the louder of the two sides. Null on both sides is "no reading".
LevelWord levelWordFor(double? leftDb, double? rightDb) {
  if (leftDb == null && rightDb == null) return LevelWord.unknown;
  final db = math.max(leftDb ?? double.negativeInfinity, rightDb ?? double.negativeInfinity);
  if (db <= levelSilentAtOrUnder) return LevelWord.silent;
  if (db < levelQuietUnder) return LevelWord.quiet;
  if (db > levelTooLoudOver) return LevelWord.tooLoud;
  return LevelWord.ok;
}

/// The level meter: left and right, each a bar and a figure in dB, and one word with a
/// shape (design 8.1, 15: a meter shows a figure and a word, never colour alone).
///
/// It draws what it is given: the screen decides how often (ten times a second at most).
/// [slow] is the staleness rule "meters hold their last value and say (slow)".
class LevelMeter extends StatelessWidget {
  const LevelMeter({
    super.key,
    required this.name,
    required this.leftDb,
    required this.rightDb,
    this.slow = false,
    this.okWord = Words.levelOk,
  });

  /// Which output or microphone this is: "main".
  final String name;

  /// Peak level in dBFS (0 is full scale), or null when not known.
  final double? leftDb;
  final double? rightDb;
  final bool slow;

  /// The word for a good level: `OK` on the board, `GOOD` for a talent's microphone.
  final String okWord;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final word = levelWordFor(leftDb, rightDb);
    final (String text, AiredShape shape) = switch (word) {
      LevelWord.unknown => (Words.levelUnknown, AiredShape.ring),
      LevelWord.silent => (Words.levelSilent, AiredShape.cross),
      LevelWord.quiet => (Words.levelQuiet, AiredShape.ring),
      LevelWord.ok => (okWord, AiredShape.tick),
      LevelWord.tooLoud => (Words.levelTooLoud, AiredShape.triangle),
    };
    final spoken = [
      Words.levelSideSpoken(Words.levelLeft, leftDb?.round()),
      Words.levelSideSpoken(Words.levelRight, rightDb?.round()),
      text,
      if (slow) Words.slowMeters,
    ].join(Words.pause);

    return Semantics(
      container: true,
      label: Words.levelTitle(name),
      value: spoken,
      excludeSemantics: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(Words.levelTitle(name), style: look.heading),
          SizedBox(height: look.gap * 0.5),
          _Side(letter: Words.levelLeftLetter, db: leftDb),
          SizedBox(height: look.gap * 0.5),
          _Side(letter: Words.levelRightLetter, db: rightDb),
          SizedBox(height: look.gap * 0.5),
          Wrap(
            spacing: look.gap * 0.75,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              ShapeMark(shape, colour: c.text),
              Text(text, style: look.state),
              if (slow) Text(Words.slowMeters, style: look.small),
            ],
          ),
        ],
      ),
    );
  }
}

class _Side extends StatelessWidget {
  const _Side({required this.letter, required this.db});
  final String letter;
  final double? db;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final scale = MediaQuery.textScalerOf(context);
    final value = db;
    final amount = value == null
        ? 0.0
        : ((value - levelSilentAtOrUnder) / -levelSilentAtOrUnder).clamp(0.0, 1.0);
    return Row(
      children: [
        SizedBox(
          width: scale.scale(18),
          child: Text(letter, style: look.small.copyWith(color: c.text)),
        ),
        Expanded(
          child: CustomPaint(
            size: Size.fromHeight(scale.scale(16)),
            painter: _BarPainter(
              amount: amount,
              track: c.meterTrack,
              fill: c.meterFill,
              edge: c.line,
              mark: c.page,
            ),
          ),
        ),
        SizedBox(width: look.gap * 0.75),
        SizedBox(
          width: scale.scale(64),
          // The figure shrinks to fit rather than clip.
          child: FittedBox(
            fit: BoxFit.scaleDown,
            alignment: Alignment.centerRight,
            child: Text(
              value == null ? Words.levelNoFigure : Words.levelDb(value.round()),
              style: look.small.copyWith(
                color: c.text,
                fontFeatures: const [FontFeature.tabularFigures()],
              ),
              maxLines: 1,
              softWrap: false,
            ),
          ),
        ),
      ],
    );
  }
}

class _BarPainter extends CustomPainter {
  const _BarPainter({
    required this.amount,
    required this.track,
    required this.fill,
    required this.edge,
    required this.mark,
  });

  final double amount;
  final Color track;
  final Color fill;
  final Color edge;
  final Color mark;

  static double _at(double db) => (db - levelSilentAtOrUnder) / -levelSilentAtOrUnder;

  @override
  void paint(Canvas canvas, Size size) {
    final all = Offset.zero & size;
    canvas.drawRect(all, Paint()..color = track);
    canvas.drawRect(
      Rect.fromLTWH(0, 0, size.width * amount, size.height),
      Paint()..color = fill,
    );
    // Two notches: where QUIET ends and where TOO LOUD starts.
    for (final db in const [levelQuietUnder, levelTooLoudOver]) {
      final x = size.width * _at(db);
      canvas.drawRect(
        Rect.fromLTWH(x - 1, 0, 2, size.height),
        Paint()..color = x < size.width * amount ? mark : edge,
      );
    }
    canvas.drawRect(
      all.deflate(0.5),
      Paint()
        ..color = edge
        ..style = PaintingStyle.stroke,
    );
  }

  @override
  bool shouldRepaint(_BarPainter old) =>
      old.amount != amount || old.track != track || old.fill != fill || old.edge != edge;
}
