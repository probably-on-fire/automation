import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import '../../core/time/clock.dart';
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
///
/// **For a screen reader** the value is not the moving picture: it changes at most once in
/// [spokenEvery], and only when something worth saying changed (the word, "(slow)", or a
/// side by [spokenStepDb] dB or more), so a meter in focus is not read out ten times a
/// second. A change that had to wait is said when its second is up even if the picture has
/// stopped moving by then, and a change of the word, of "(slow)" or of [notLive] never
/// waits: a screen reader is never left with "OK" while the screen says otherwise.
class LevelMeter extends StatefulWidget {
  const LevelMeter({
    super.key,
    required this.name,
    required this.leftDb,
    required this.rightDb,
    this.slow = false,
    this.notLive = false,
    this.okWord = Words.levelOk,
    this.clock,
  });

  static const Duration spokenEvery = Duration(seconds: 1);
  static const double spokenStepDb = 3;

  /// Which output or microphone this is: "main".
  final String name;

  /// Peak level in dBFS (0 is full scale), or null when not known.
  final double? leftDb;
  final double? rightDb;
  final bool slow;

  /// The display is not live: the bars are the last ones known, and it says "(not live)".
  final bool notLive;

  /// The word for a good level: `OK` on the board, `GOOD` for a talent's microphone.
  final String okWord;

  /// The steady clock the screen-reader value is paced with; tests pass a fake one.
  final MonotonicClock? clock;

  @override
  State<LevelMeter> createState() => _LevelMeterState();
}

class _LevelMeterState extends State<LevelMeter> {
  late final MonotonicClock _clock = widget.clock ?? StopwatchClock();

  // What a screen reader was last given, and when.
  String? _spoken;
  Duration _spokenAt = Duration.zero;
  LevelWord? _spokenWord;
  double? _spokenLeft;
  double? _spokenRight;
  bool _spokenSlow = false;
  bool _spokenNotLive = false;
  Timer? _flush;

  @override
  void dispose() {
    _flush?.cancel();
    super.dispose();
  }
  String? _spokenFor;

  static bool _moved(double? now, double? then) {
    if (now == null || then == null) return now != then;
    return (now - then).abs() >= LevelMeter.spokenStepDb;
  }

  /// The value for a screen reader: [fresh] when it is time and worth it, else the last.
  String _paced(String fresh, LevelWord word) {
    // Another meter altogether (its name or its good word changed) is said at once.
    final meter = [widget.name, widget.okWord].join(Words.pause);
    final otherMeter = _spoken == null || _spokenFor != meter;
    // The word and the two notes are what the meter means: they never wait.
    final mustSay = word != _spokenWord ||
        widget.slow != _spokenSlow ||
        widget.notLive != _spokenNotLive;
    final figuresMoved =
        _moved(widget.leftDb, _spokenLeft) || _moved(widget.rightDb, _spokenRight);
    final now = _clock.elapsed;
    final waited = now - _spokenAt;
    if (otherMeter || mustSay || (figuresMoved && waited >= LevelMeter.spokenEvery)) {
      _flush?.cancel();
      _flush = null;
      _spoken = fresh;
      _spokenAt = now;
      _spokenWord = word;
      _spokenLeft = widget.leftDb;
      _spokenRight = widget.rightDb;
      _spokenSlow = widget.slow;
      _spokenNotLive = widget.notLive;
      _spokenFor = meter;
    } else if (figuresMoved) {
      // Said when its second is up, even if nothing draws this meter again before then.
      _flush ??= Timer(LevelMeter.spokenEvery - waited, () {
        _flush = null;
        if (mounted) setState(() => _spokenAt = _clock.elapsed - LevelMeter.spokenEvery);
      });
    }
    return _spoken!;
  }

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final name = widget.name;
    final leftDb = widget.leftDb;
    final rightDb = widget.rightDb;
    final slow = widget.slow;
    final notLive = widget.notLive;
    final okWord = widget.okWord;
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
      if (notLive) Words.levelNotLive,
    ].join(Words.pause);

    return Semantics(
      container: true,
      label: Words.levelTitle(name),
      value: _paced(spoken, word),
      excludeSemantics: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            Words.levelTitle(name),
            style: look.heading,
            maxLines: 2,
            overflow: TextOverflow.ellipsis,
          ),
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
              if (notLive) Text(Words.levelNotLive, style: look.small),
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
