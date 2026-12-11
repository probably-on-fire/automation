import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../../core/commands/press_rules.dart';
import '../../core/live/screen_rules.dart';
import '../../core/time/clock.dart';
import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'big_button.dart';
import 'shape_mark.dart';

/// The hold-to-confirm control, for anything that makes silence or takes the station off
/// its log (design 9.1): Stop, Go live, Back to the station.
///
/// One finger (or the mouse) held inside the button for the whole time; a bar grows along
/// the button while it is held. Letting go early, sliding off, or a second finger cancels
/// and nothing is done. A tap, a double tap and a key held down can never set it off. The
/// rule itself is the app core's [HoldToConfirm]; this widget feeds it and draws it.
///
/// [onConfirmed] is called exactly once per completed hold, at the moment the time is up,
/// without waiting for the finger to lift.
///
/// **Without a finger.** A hold cannot be made with a keyboard or a screen reader, so there
/// the control asks instead: Enter or Space (or the screen reader's "activate") opens a
/// question under the button with **No** first and in focus; the action needs a second,
/// separate press on **Yes**. No single key, and no key held down, can confirm.
class HoldToConfirmButton extends StatefulWidget {
  const HoldToConfirmButton({
    super.key,
    required this.label,
    required this.sentence,
    required this.onConfirmed,
    this.control = const ControlState(enabled: true),
    this.waiting = false,
    this.kind = BigButtonKind.danger,
    this.hold = const Duration(seconds: 1),
    this.clock,
  });

  /// The words on the button: `STOP`, `HOLD TO GO LIVE`.
  final String label;

  /// What will happen, shown under the button all the time: "Stop the station? It will be
  /// SILENT until someone presses Back to log."
  final String sentence;
  final VoidCallback onConfirmed;

  /// Whether the staleness state allows this control now. A control that stays on while
  /// the display is not live carries its added line here, and it is shown.
  final ControlState control;

  /// The command has been sent and Aired has not answered yet.
  final bool waiting;
  final BigButtonKind kind;
  final Duration hold;

  /// The steady clock the hold is timed with; tests pass a fake one.
  final MonotonicClock? clock;

  @override
  State<HoldToConfirmButton> createState() => _HoldToConfirmButtonState();
}

class _HoldToConfirmButtonState extends State<HoldToConfirmButton>
    with SingleTickerProviderStateMixin {
  late MonotonicClock _clock;
  late HoldToConfirm _hold;
  late final Ticker _ticker;
  final GlobalKey _boxKey = GlobalKey();
  final FocusNode _focus = FocusNode();
  final FocusNode _noFocus = FocusNode();

  bool _focused = false;
  bool _keyDown = false;

  /// The question for people who cannot hold is showing.
  bool _asking = false;

  /// What the last try came to, said under the button until the next try.
  String? _note;

  bool get _on => widget.control.enabled && !widget.waiting;

  @override
  void initState() {
    super.initState();
    _clock = widget.clock ?? StopwatchClock();
    _hold = HoldToConfirm(_clock, hold: widget.hold);
    _ticker = createTicker(_onTick);
  }

  @override
  void didUpdateWidget(HoldToConfirmButton old) {
    super.didUpdateWidget(old);
    if (widget.clock != old.clock || widget.hold != old.hold) {
      _clock = widget.clock ?? _clock;
      _abandon();
    }
    if (!_on && (old.control.enabled && !old.waiting)) {
      // Switched off mid-hold or mid-question: nothing is sent, now or later (design 9.2).
      final wasBusy = _hold.holding || _asking;
      _abandon();
      _asking = false;
      if (wasBusy && !widget.control.enabled) _note = Words.notSentNotLive;
    }
  }

  @override
  void dispose() {
    _ticker.dispose();
    _focus.dispose();
    _noFocus.dispose();
    super.dispose();
  }

  /// Throws the hold in progress away.
  void _abandon() {
    _hold = HoldToConfirm(_clock, hold: widget.hold);
    if (_ticker.isActive) _ticker.stop();
  }

  void _confirmed() {
    if (_ticker.isActive) _ticker.stop();
    setState(() {
      _asking = false;
      _note = null;
    });
    widget.onConfirmed();
  }

  void _onTick(Duration _) {
    if (_hold.tick()) {
      _confirmed();
      return;
    }
    if (!_hold.holding) _ticker.stop();
    setState(() {});
  }

  bool _inside(Offset globalPosition) {
    final box = _boxKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return false;
    return (Offset.zero & box.size).contains(box.globalToLocal(globalPosition));
  }

  void _down(PointerDownEvent e) {
    if (!_on || _asking) return;
    final was = _hold.holding;
    _hold.pointerDown(e.pointer);
    if (_hold.holding && !_ticker.isActive) _ticker.start();
    // A second finger or a palm spoils the hold that was running.
    setState(() => _note = was && !_hold.holding ? Words.holdCancelled : null);
  }

  void _move(PointerMoveEvent e) {
    if (!_on) return;
    final was = _hold.holding;
    _hold.pointerMove(e.pointer, inside: _inside(e.position));
    if (was && !_hold.holding) setState(() => _note = Words.holdCancelled);
  }

  void _up(PointerUpEvent e) {
    if (!_on) return;
    final was = _hold.holding;
    if (_hold.pointerUp(e.pointer)) {
      _confirmed();
      return;
    }
    if (_ticker.isActive && !_hold.holding) _ticker.stop();
    setState(() {
      if (was) _note = Words.holdLetGo;
    });
  }

  void _cancel(PointerCancelEvent e) {
    // The system took the touch away (a scroll, a call): never a confirmation.
    _hold.pointerUp(e.pointer);
    if (_ticker.isActive && !_hold.holding) _ticker.stop();
    setState(() {});
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    final key = event.logicalKey;
    final isPressKey = key == LogicalKeyboardKey.enter ||
        key == LogicalKeyboardKey.numpadEnter ||
        key == LogicalKeyboardKey.space;
    if (!isPressKey) return KeyEventResult.ignored;
    // The core's rule: a key never confirms a hold. It always answers false.
    if (_hold.key()) _confirmed();
    if (event is KeyDownEvent) {
      _keyDown = true;
    } else if (event is KeyUpEvent && _keyDown) {
      _keyDown = false;
      _ask();
    }
    return KeyEventResult.handled;
  }

  void _ask() {
    if (!_on || _asking) return;
    _abandon();
    setState(() {
      _asking = true;
      _note = null;
    });
    // The focus goes to No, so the key that asked cannot also answer Yes.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _asking) _noFocus.requestFocus();
    });
  }

  void _answerNo() {
    setState(() => _asking = false);
    _focus.requestFocus();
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
    final holding = _hold.holding;
    final seconds = (widget.hold.inMilliseconds / 1000).ceil();
    final String under = widget.waiting
        ? Words.sending
        : !widget.control.enabled
            ? Words.controlOff
            : holding
                ? Words.holdKeepHolding
                : Words.holdHint(seconds);
    final line = widget.control.enabled ? widget.control.line : null;

    final button = Semantics(
      container: true,
      button: true,
      enabled: _on,
      focusable: true,
      focused: _focused,
      label: [widget.label, under].join(Words.pause),
      hint: [widget.sentence, ?line, Words.holdWithoutAFinger].join(Words.space),
      onTap: _on && !_asking ? _ask : null,
      excludeSemantics: true,
      child: Focus(
        focusNode: _focus,
        canRequestFocus: _on,
        onFocusChange: (f) => setState(() {
          _focused = f;
          if (!f) _keyDown = false;
        }),
        onKeyEvent: _onKey,
        child: Listener(
          behavior: HitTestBehavior.opaque,
          onPointerDown: _down,
          onPointerMove: _move,
          onPointerUp: _up,
          onPointerCancel: _cancel,
          child: ButtonBox(
            key: _boxKey,
            tone: tone,
            focused: _focused,
            off: !_on,
            fill: _hold.progress,
            child: ButtonWords(
              label: widget.label,
              detail: _on ? under : null,
              stateWord: _on ? null : under,
              shape: widget.kind == BigButtonKind.danger ? AiredShape.square : null,
              colour: tone.fg,
            ),
          ),
        ),
      ),
    );

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        button,
        SizedBox(height: look.gap * 0.5),
        Text(widget.sentence, style: look.body),
        if (line != null) Text(line, style: look.small),
        if (_note != null)
          Semantics(
            liveRegion: true,
            child: Text(_note!, style: look.small.copyWith(color: c.text)),
          ),
        if (_asking) ...[
          SizedBox(height: look.gap),
          Semantics(
            liveRegion: true,
            child: Text(Words.holdAsk(widget.label), style: look.body),
          ),
          SizedBox(height: look.gap),
          Wrap(
            spacing: look.gap,
            runSpacing: look.gap,
            children: [
              BigButton(label: Words.no, focusNode: _noFocus, onPressed: _answerNo),
              BigButton(
                label: Words.holdYes(widget.label),
                kind: widget.kind,
                onPressed: _confirmed,
              ),
            ],
          ),
        ],
      ],
    );
  }
}
