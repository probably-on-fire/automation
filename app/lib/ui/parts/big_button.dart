import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../../core/live/freshness.dart';
import '../../core/live/screen_rules.dart';
import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'shape_mark.dart';

/// What a button is for; it sets the colour and, for [danger], the shape.
enum BigButtonKind {
  plain,

  /// The main control of a screen (Start next).
  main,

  /// Makes silence or takes the station off its log (Stop).
  danger,

  /// The safe direction (Back to log, Let Aired take over).
  safe,
}

/// The big button: one tap, at least 64 points square (56 on a phone).
///
/// It knows nothing about the network. There are three kinds, and the kind decides whether
/// the button can ever be lit while the display is not live:
///
/// - `BigButton(control:, level:)` — **a control that acts on the station.** It is given
///   which control it is (the app core's [AiredControl]) and the staleness level
///   ([Freshness]) and asks the core's one rule, `controlState`, itself. It cannot be told
///   "you are on": when the rule says off it shows the "switched off" look with the word
///   **Off** and nothing can press it; a safe control that stays on shows the core's added
///   line.
/// - `BigButton.actsOnPicture(level:)` — a control that acts on the station but has no
///   name in the core's list yet (**I've seen this**). It follows the rule for controls
///   that act on what the screen shows: off unless live.
/// - `BigButton.local(...)` — **a control that does not act on the station at all**: a
///   menu, **No**, **Details**, **Try now**. Always on. It cannot have the look of an
///   on-air control (no main, danger or safe colour) and cannot be "sending".
///   `test/ui/station_controls_test.dart` scans all of `lib/` and fails if one of these
///   sends a command.
///
/// Also: [waiting] (the press has been sent and Aired has not answered: off, says
/// **Sending…**), and [onPressed] null when pressing would do nothing (Back to log while
/// on the log).
///
/// With a keyboard it is pressed by Enter or Space, once per press of the key: a key held
/// down does not press it again and again.
class BigButton extends StatefulWidget {
  const BigButton({
    super.key,
    required this.label,
    required this.onPressed,
    required AiredControl this.control,
    required Freshness this.level,
    this.detail,
    this.waiting = false,
    this.kind = BigButtonKind.plain,
    this.shape,
    this.autofocus = false,
    this.focusNode,
    this.pointer = true,
    this.onAccessibilityFocus,
  }) : _local = false;

  const BigButton.actsOnPicture({
    super.key,
    required this.label,
    required this.onPressed,
    required Freshness this.level,
    this.detail,
    this.waiting = false,
    this.shape,
    this.autofocus = false,
    this.focusNode,
  })  : control = null,
        kind = BigButtonKind.plain,
        pointer = true,
        onAccessibilityFocus = null,
        _local = false;

  const BigButton.local({
    super.key,
    required this.label,
    required this.onPressed,
    this.detail,
    this.shape,
    this.autofocus = false,
    this.focusNode,
    this.onAccessibilityFocus,
  })  : control = null,
        level = null,
        waiting = false,
        kind = BigButtonKind.plain,
        pointer = true,
        _local = true;

  /// The words on the button, exactly as the word list has them.
  final String label;

  /// A second line: the item the button acts on, or a cart's length.
  final String? detail;
  final VoidCallback? onPressed;

  /// Which control this is, and how fresh the picture is. Null only as the constructors
  /// above allow.
  final AiredControl? control;
  final Freshness? level;
  final bool _local;
  final bool waiting;
  final BigButtonKind kind;

  /// A shape before the words. [BigButtonKind.danger] has a square when none is given.
  final AiredShape? shape;
  final bool autofocus;
  final FocusNode? focusNode;

  /// False: a finger or the mouse cannot press it; only the keyboard and a screen reader
  /// can (the **Yes** of a hold-to-confirm's question).
  final bool pointer;

  /// A screen reader's own focus arrived on this button.
  final VoidCallback? onAccessibilityFocus;

  @override
  State<BigButton> createState() => _BigButtonState();
}

class _BigButtonState extends State<BigButton> {
  bool _focused = false;
  bool _pressed = false;
  bool _keyDown = false;

  /// Whether the staleness state allows this control, and the line that goes with it:
  /// always from the core's rule, except for a control that does not act on the station.
  ({bool enabled, String? line}) get _gate {
    if (widget._local) return (enabled: true, line: null);
    // Every control that acts on the picture gets the same answer from the rule, so one
    // of them stands in for a control the core's list has no name for yet.
    final state = controlState(widget.control ?? AiredControl.skip, widget.level!);
    return (enabled: state.enabled, line: state.line);
  }

  bool get _on => _gate.enabled && !widget.waiting && widget.onPressed != null;

  void _press() {
    if (_on) widget.onPressed!();
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    final key = event.logicalKey;
    final isPressKey = key == LogicalKeyboardKey.enter ||
        key == LogicalKeyboardKey.numpadEnter ||
        key == LogicalKeyboardKey.space;
    if (!isPressKey) return KeyEventResult.ignored;
    if (event is KeyDownEvent) {
      _keyDown = true;
    } else if (event is KeyUpEvent && _keyDown) {
      // One press per press of the key; a KeyRepeatEvent never gets here.
      _keyDown = false;
      _press();
    }
    return KeyEventResult.handled;
  }

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final tone = !_on
        ? c.off
        : switch (widget.kind) {
            BigButtonKind.plain => c.plain,
            BigButtonKind.main => c.main,
            BigButtonKind.danger => c.danger,
            BigButtonKind.safe => c.safe,
          };
    final shape = widget.shape ??
        (widget.kind == BigButtonKind.danger ? AiredShape.square : null);
    final String? stateWord = widget.waiting
        ? Words.sending
        : !_gate.enabled
            ? Words.controlOff
            : null;
    // A control that stays on while the display is not live says so (design 9.2).
    final String? line = _on ? _gate.line : null;
    final words = [
      widget.label,
      ?widget.detail,
      ?stateWord,
      ?line,
    ].join(Words.pause);

    return Semantics(
      container: true,
      button: true,
      enabled: _on,
      focusable: true,
      focused: _focused,
      label: words,
      onTap: _on ? _press : null,
      onDidGainAccessibilityFocus: widget.onAccessibilityFocus,
      excludeSemantics: true,
      child: Focus(
        focusNode: widget.focusNode,
        autofocus: widget.autofocus,
        canRequestFocus: _on,
        onFocusChange: (f) => setState(() {
          _focused = f;
          if (!f) _keyDown = false;
        }),
        onKeyEvent: _onKey,
        child: MouseRegion(
          cursor: _on && widget.pointer ? SystemMouseCursors.click : SystemMouseCursors.basic,
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTapDown: _on && widget.pointer ? (_) => setState(() => _pressed = true) : null,
            onTapCancel: () => setState(() => _pressed = false),
            onTapUp: (_) => setState(() => _pressed = false),
            onTap: _on && widget.pointer ? _press : null,
            child: ButtonBox(
              tone: tone,
              focused: _focused,
              pressed: _pressed,
              off: !_on,
              child: ButtonWords(
                label: widget.label,
                detail: widget.detail,
                stateWord: stateWord,
                stateShape: widget.waiting ? AiredShape.dots : AiredShape.cross,
                line: line,
                shape: shape,
                colour: tone.fg,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The box every control is drawn in: the least size, the edge, the focus mark, and the
/// "switched off" look (a broken edge and a cross, as well as the grey).
class ButtonBox extends StatelessWidget {
  const ButtonBox({
    super.key,
    required this.tone,
    required this.child,
    this.focused = false,
    this.pressed = false,
    this.off = false,
    this.fill = 0,
  });

  final Tone tone;
  final Widget child;
  final bool focused;
  final bool pressed;
  final bool off;

  /// How far a bar along the bottom of the box has grown from the left, 0 to 1 (the
  /// hold-to-confirm progress). The bar is in the text colour, so it shows without colour.
  final double fill;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    return ConstrainedBox(
      constraints: BoxConstraints(minWidth: look.target, minHeight: look.target),
      child: CustomPaint(
        painter: _BoxPainter(
          bg: tone.bg,
          edge: tone.edge,
          edgeWidth: look.edge,
          focusOuter: focused ? look.colours.focus : null,
          focusInner: look.colours.focusInner,
          focusWidth: look.focusEdge,
          radius: look.radius,
          broken: off && !focused,
          fill: fill,
          fillColour: tone.fg,
          pressed: pressed,
          pressColour: tone.fg,
        ),
        child: Padding(
          padding: EdgeInsets.symmetric(horizontal: look.pad, vertical: look.gap),
          child: child,
        ),
      ),
    );
  }
}

/// The words in a control: a shape, the label, and smaller lines under it.
class ButtonWords extends StatelessWidget {
  const ButtonWords({
    super.key,
    required this.label,
    required this.colour,
    this.detail,
    this.stateWord,
    this.stateShape = AiredShape.cross,
    this.line,
    this.shape,
    this.detailAlso,
  });

  /// Another [detail] this control shows at other moments, whose room is kept too. The
  /// hold button gives its other hint ("Hold for 1 second" / "Keep holding"), so that
  /// changing from one to the other can never make the button a different size under a
  /// finger that is holding it. It is not drawn and not read out.
  final String? detailAlso;

  /// The most lines the label and the item line may each take. A longer one ends in "…"
  /// (a screen reader still gets all of it), so a long title can never push the controls
  /// beside or under this one out of place.
  static const int mostLines = 2;

  final String label;
  final String? detail;
  final String? stateWord;

  /// The mark beside [stateWord]: a cross for Off, dots for Sending.
  final AiredShape stateShape;
  final String? line;
  final AiredShape? shape;
  final Color colour;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final big = look.control.copyWith(color: colour);
    final little = look.small.copyWith(color: colour);
    return Center(
      widthFactor: 1,
      heightFactor: 1,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (shape != null) ...[
                ShapeMark(shape!, colour: colour, size: 16),
                SizedBox(width: look.gap * 0.75),
              ],
              Flexible(
                child: Text(
                  label,
                  style: big,
                  textAlign: TextAlign.center,
                  maxLines: mostLines,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
          if (detail != null)
            Stack(
              alignment: Alignment.center,
              children: [
                if (detailAlso != null)
                  ExcludeSemantics(
                    child: Opacity(
                      opacity: 0,
                      child: RichText(
                        text: TextSpan(text: detailAlso, style: little),
                        textAlign: TextAlign.center,
                        maxLines: mostLines,
                        overflow: TextOverflow.ellipsis,
                        textScaler: MediaQuery.textScalerOf(context),
                      ),
                    ),
                  ),
                Text(
                  detail!,
                  style: little,
                  textAlign: TextAlign.center,
                  maxLines: mostLines,
                  overflow: TextOverflow.ellipsis,
                ),
              ],
            ),
          if (stateWord != null)
            Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                ShapeMark(stateShape, colour: colour, size: 11),
                SizedBox(width: look.gap * 0.5),
                Flexible(child: Text(stateWord!, style: little)),
              ],
            ),
          if (line != null) Text(line!, style: little, textAlign: TextAlign.center),
        ],
      ),
    );
  }
}

class _BoxPainter extends CustomPainter {
  const _BoxPainter({
    required this.bg,
    required this.edge,
    required this.edgeWidth,
    required this.focusOuter,
    required this.focusInner,
    required this.focusWidth,
    required this.radius,
    required this.broken,
    required this.fill,
    required this.fillColour,
    required this.pressed,
    required this.pressColour,
  });

  final Color bg;
  final Color edge;
  final double edgeWidth;

  /// The focus mark, when in focus: a ring at the edge and a second ring just inside it.
  final Color? focusOuter;
  final Color focusInner;
  final double focusWidth;
  final double radius;
  final bool broken;
  final double fill;
  final Color fillColour;
  final bool pressed;
  final Color pressColour;

  @override
  void paint(Canvas canvas, Size size) {
    final box = RRect.fromRectAndRadius(
      (Offset.zero & size).deflate(edgeWidth / 2),
      Radius.circular(radius),
    );
    canvas.drawRRect(box, Paint()..color = bg);
    if (fill > 0) {
      canvas.save();
      canvas.clipRRect(box);
      canvas.drawRect(
        Rect.fromLTWH(0, size.height - 10, size.width * fill.clamp(0, 1), 10),
        Paint()..color = fillColour,
      );
      canvas.restore();
    }
    if (pressed) {
      canvas.drawRRect(box, Paint()..color = pressColour.withValues(alpha: 0.18));
    }
    final outer = focusOuter;
    if (outer != null) {
      final ring = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = focusWidth;
      RRect at(double inset) => RRect.fromRectAndRadius(
            (Offset.zero & size).deflate(inset),
            Radius.circular((radius - inset).clamp(0, radius)),
          );
      canvas.drawRRect(at(focusWidth / 2), ring..color = outer);
      canvas.drawRRect(at(focusWidth * 1.5), ring..color = focusInner);
      return;
    }
    final line = Paint()
      ..color = edge
      ..style = PaintingStyle.stroke
      ..strokeWidth = edgeWidth;
    if (!broken) {
      canvas.drawRRect(box, line);
      return;
    }
    // A broken edge: the shape that says "off" without colour.
    const dash = 8.0;
    for (final metric in (Path()..addRRect(box)).computeMetrics()) {
      for (double at = 0; at < metric.length; at += dash * 2) {
        canvas.drawPath(metric.extractPath(at, at + dash), line);
      }
    }
  }

  @override
  bool shouldRepaint(_BoxPainter old) =>
      old.bg != bg ||
      old.edge != edge ||
      old.edgeWidth != edgeWidth ||
      old.focusOuter != focusOuter ||
      old.broken != broken ||
      old.fill != fill ||
      old.fillColour != fillColour ||
      old.pressed != pressed;
}
