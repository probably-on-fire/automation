import 'dart:math' as math;

import 'package:flutter/widgets.dart';

/// The shapes that go with a state's word and colour (design 15). They are drawn, not
/// typed, so they look the same on every device and never wait for a font.
enum AiredShape {
  /// ● live, fine.
  dot,

  /// ◐ slow.
  half,

  /// ○ not live, stopped, quiet.
  ring,

  /// ▲ urgent, too loud.
  triangle,

  /// ◆ warning.
  diamond,

  /// ✕ lost, silent, off.
  cross,

  /// ✔ done, good.
  tick,

  /// ■ stop.
  square,

  /// ··· sent, waiting for an answer.
  dots,
}

/// One shape, drawn in [colour]. It grows with the device's text size, like the words
/// beside it. It says nothing to a screen reader: the word beside it does.
class ShapeMark extends StatelessWidget {
  const ShapeMark(this.shape, {super.key, required this.colour, this.size = 18});

  final AiredShape shape;
  final Color colour;
  final double size;

  @override
  Widget build(BuildContext context) {
    final s = MediaQuery.textScalerOf(context).scale(size);
    return ExcludeSemantics(
      child: CustomPaint(size: Size.square(s), painter: _ShapePainter(shape, colour)),
    );
  }
}

class _ShapePainter extends CustomPainter {
  const _ShapePainter(this.shape, this.colour);
  final AiredShape shape;
  final Color colour;

  @override
  void paint(Canvas canvas, Size size) {
    final d = size.shortestSide;
    final c = size.center(Offset.zero);
    final r = d / 2;
    final fill = Paint()..color = colour;
    final stroke = Paint()
      ..color = colour
      ..style = PaintingStyle.stroke
      ..strokeWidth = math.max(2, d * 0.16)
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round;
    final inset = stroke.strokeWidth / 2;
    switch (shape) {
      case AiredShape.dot:
        canvas.drawCircle(c, r, fill);
      case AiredShape.ring:
        canvas.drawCircle(c, r - inset, stroke);
      case AiredShape.half:
        canvas.drawCircle(c, r - inset, stroke);
        canvas.drawArc(
          Rect.fromCircle(center: c, radius: r - inset),
          math.pi / 2,
          math.pi,
          true,
          fill,
        );
      case AiredShape.triangle:
        canvas.drawPath(
          Path()
            ..moveTo(c.dx, c.dy - r)
            ..lineTo(c.dx + r, c.dy + r * 0.85)
            ..lineTo(c.dx - r, c.dy + r * 0.85)
            ..close(),
          fill,
        );
      case AiredShape.diamond:
        canvas.drawPath(
          Path()
            ..moveTo(c.dx, c.dy - r)
            ..lineTo(c.dx + r, c.dy)
            ..lineTo(c.dx, c.dy + r)
            ..lineTo(c.dx - r, c.dy)
            ..close(),
          fill,
        );
      case AiredShape.cross:
        final k = r - inset;
        canvas.drawLine(c + Offset(-k, -k), c + Offset(k, k), stroke);
        canvas.drawLine(c + Offset(k, -k), c + Offset(-k, k), stroke);
      case AiredShape.tick:
        canvas.drawPath(
          Path()
            ..moveTo(c.dx - r + inset, c.dy + r * 0.05)
            ..lineTo(c.dx - r * 0.3, c.dy + r - inset)
            ..lineTo(c.dx + r - inset, c.dy - r + inset),
          stroke,
        );
      case AiredShape.square:
        canvas.drawRect(Rect.fromCircle(center: c, radius: r * 0.85), fill);
      case AiredShape.dots:
        for (final dx in [-r * 0.72, 0.0, r * 0.72]) {
          canvas.drawCircle(c + Offset(dx, 0), r * 0.24, fill);
        }
    }
  }

  @override
  bool shouldRepaint(_ShapePainter old) => old.shape != shape || old.colour != colour;
}
