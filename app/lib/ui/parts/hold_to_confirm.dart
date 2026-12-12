import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../../core/commands/press_rules.dart';
import '../../core/live/freshness.dart';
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
/// timing rule is the app core's [HoldToConfirm]; this widget feeds it and draws it.
///
/// [onConfirmed] is called exactly once per completed hold, at the moment the time is up,
/// without waiting for the finger to lift. It is the callback the button had **when the
/// finger went down**: a hold never fires anything else.
///
/// **A hold is thrown away, and nothing is done,** when:
/// - the button changes under the finger: its [action], [label], [sentence] or [kind], or
///   it is switched off or starts waiting;
/// - the app or its window stops being in front, the screen is covered by another, or the
///   button leaves the screen;
/// - any other finger or palm is on the button, until every one has lifted.
///
/// **A lost finger must never jam the button.** If a finger's lift never reaches the app
/// (it was let go outside the window, or a system question took the screen), the button
/// forgets every finger when the app stops being in front, when it leaves the screen, and
/// when the system cancels a touch; and it forgets any finger it has heard nothing from for
/// [forgetAfter]. After that the next single finger can hold as usual. (The cost: a palm
/// lying perfectly still for that long stops counting as a second finger.)
///
/// And at the moment the time is up it checks again that all of that still holds and that
/// its one finger is still known to be down.
///
/// One thing it cannot see: a hold that completes in the very frame the display stops
/// being live is confirmed before this widget is told. The app core's command sender
/// checks the staleness state again when it sends, and refuses it.
///
/// **Without a finger.** A hold cannot be made with a keyboard or a screen reader, so there
/// the control asks instead: Enter or Space (or the screen reader's "activate") opens a
/// question under the button, with what will happen read out, and **No** in focus. The
/// action needs a second, separate press on **Yes**, by keyboard or screen reader only: a
/// finger or the mouse on **Yes** does nothing, and must still do the full hold on the
/// button. The question closes by itself, with nothing done: [askFor] after the last key or
/// focus move inside it when it was opened by keyboard, [askForAssistive] after the last
/// move of a screen reader's focus when it was opened by a screen reader (which needs time
/// to read the question out); when the keyboard focus leaves it; when the staleness state
/// changes; and when the button changes. **Yes** checks the time again itself, and asks
/// the app core's [OpenQuestion] whether it may still confirm.
/// No single key, and no key held down, can confirm.
///
/// The two ways differ in one thing while the display goes not live: a finger's hold on a
/// control that stays on (Stop) carries on, because stopping must not be made harder; an
/// open question on the same control is closed, and can simply be asked again.
class HoldToConfirmButton extends StatefulWidget {
  const HoldToConfirmButton({
    super.key,
    required this.label,
    required this.sentence,
    required this.action,
    required this.control,
    required this.level,
    required this.onConfirmed,
    this.waiting = false,
    this.kind = BigButtonKind.danger,
    this.hold = const Duration(seconds: 1),
    this.askFor = const Duration(seconds: 5),
    this.askForAssistive = const Duration(seconds: 20),
    this.clock,
    this.fitWords = false,
  });

  /// The words on the button: `STOP`, `HOLD TO GO LIVE`.
  final String label;

  /// What will happen, shown under the button all the time: "Stop the station? It will be
  /// SILENT until someone presses Back to log."
  final String sentence;

  /// What this button does, as something that can be compared (the core's
  /// `AiredControl.stop`, or any value that differs between two actions). When it changes,
  /// a hold in progress and an open question are thrown away.
  final Object action;

  /// Which control this is, and how fresh the picture is. The control asks the app core's
  /// one rule (`controlState`) itself; it cannot be told "you are on". A control that
  /// stays on while the display is not live shows the core's added line.
  final AiredControl control;
  final Freshness level;
  final VoidCallback onConfirmed;

  /// The command has been sent and Aired has not answered yet.
  final bool waiting;
  final BigButtonKind kind;
  final Duration hold;

  /// How long the question stays open after the last key or focus move in it (keyboard).
  final Duration askFor;

  /// The same, when a screen reader opened it: counted from its last move of focus.
  final Duration askForAssistive;

  /// A finger the button has heard nothing from for this long is forgotten: three times
  /// the hold, so never during a hold.
  Duration get forgetAfter => hold * 3;

  /// For a place of limited height (the board's fixed strip): the button keeps its full
  /// size and its place, and everything under it (the sentence, the added line, a note,
  /// the keyboard's question) is drawn smaller when there is not room for it. Nothing
  /// under the button can then move or resize the button, during a hold or at any time:
  /// room is kept for both of the button's hints and one line is kept for the note.
  final bool fitWords;

  /// The steady clock the hold is timed with; tests pass a fake one.
  final MonotonicClock? clock;

  @override
  State<HoldToConfirmButton> createState() => _HoldToConfirmButtonState();
}

class _HoldToConfirmButtonState extends State<HoldToConfirmButton>
    with SingleTickerProviderStateMixin, WidgetsBindingObserver {
  late MonotonicClock _clock;
  late HoldToConfirm _hold;
  late final Ticker _ticker;
  final GlobalKey _boxKey = GlobalKey();
  final FocusNode _focus = FocusNode();
  final FocusNode _noFocus = FocusNode();

  /// Every finger now down that first touched this button, with when it was last heard
  /// from.
  final Map<int, Duration> _pointers = {};

  /// More than one finger has been down together: nothing counts until all are up.
  bool _crowded = false;

  /// What a completed hold will call: the callback as it was when the finger went down.
  VoidCallback? _armed;

  bool _focused = false;
  bool _keyDown = false;

  /// The question for people who cannot hold is showing, since [_askedAt], and will call
  /// [_asked].
  bool _asking = false;
  VoidCallback? _asked;
  bool _questionHadFocus = false;

  /// Opened by a screen reader (the longer limit), and when something last happened in it.
  bool _askedAssistive = false;
  Duration _askActivity = Duration.zero;

  /// The core's rule for a question left open: once the display has not been live, it may
  /// not confirm.
  OpenQuestion? _question;

  /// What the last try came to, said under the button until the next try.
  String? _note;

  ControlState get _state => controlState(widget.control, widget.level);
  bool get _on => _state.enabled && !widget.waiting;

  Duration get _askLimit => _askedAssistive ? widget.askForAssistive : widget.askFor;
  bool get _askExpired => _clock.elapsed - _askActivity >= _askLimit;

  /// Something happened inside the question: the limit starts again.
  void _askTouched() {
    if (_asking && !_askExpired) _askActivity = _clock.elapsed;
  }

  /// Forgets every finger: a lift that was lost must not jam the button.
  void _forgetPointers() {
    _pointers.clear();
    _crowded = false;
  }

  /// Forgets fingers not heard from for [HoldToConfirmButton.forgetAfter].
  void _forgetOldPointers() {
    final now = _clock.elapsed;
    _pointers.removeWhere((_, last) => now - last >= widget.forgetAfter);
    if (_pointers.isEmpty) _crowded = false;
  }

  @override
  void initState() {
    super.initState();
    _clock = widget.clock ?? StopwatchClock();
    _hold = HoldToConfirm(_clock, hold: widget.hold);
    _ticker = createTicker(_onTick);
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void didUpdateWidget(HoldToConfirmButton old) {
    super.didUpdateWidget(old);
    if (widget.clock != old.clock) _clock = widget.clock ?? _clock;
    final was = controlState(old.control, old.level);
    final now = _state;
    final wasOn = was.enabled && !old.waiting;
    _question?.follow(widget.level);
    final buttonChanged = widget.action != old.action ||
        widget.control != old.control ||
        widget.label != old.label ||
        widget.sentence != old.sentence ||
        widget.kind != old.kind ||
        widget.hold != old.hold ||
        widget.clock != old.clock;
    final busy = _hold.holding || _asking;
    if (buttonChanged || _on != wasOn) {
      // Never fire, now or later, for a button that is not the one that was pressed.
      _dropEverything(
        busy ? (!now.enabled && was.enabled ? Words.notSentNotLive : Words.holdChanged) : _note,
      );
    } else if (_asking && (now.line != was.line || _question?.mayConfirm == false)) {
      // The staleness state changed under an open question (design 9.2).
      _closeQuestion(_question?.line ?? Words.holdAskClosed);
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Another screen has been put over this one.
    final route = ModalRoute.of(context);
    if (route != null && !route.isCurrent) {
      if (_hold.holding || _asking) _dropEverything(Words.holdAway);
      _forgetPointers();
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    // The app or its window is no longer in front (another window, a system question, the
    // phone locking). A finger "still down" can no longer be trusted.
    if (state != AppLifecycleState.resumed) {
      _dropEverythingIfBusy();
      // Its lift may never be delivered.
      _forgetPointers();
    }
  }

  @override
  void deactivate() {
    _hold = HoldToConfirm(_clock, hold: widget.hold);
    _armed = null;
    _asking = false;
    _asked = null;
    _question = null;
    _forgetPointers();
    if (_ticker.isActive) _ticker.stop();
    super.deactivate();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _ticker.dispose();
    _focus.dispose();
    _noFocus.dispose();
    super.dispose();
  }

  /// Throws away a hold in progress and an open question; nothing is done.
  void _dropEverything(String? note) {
    _hold = HoldToConfirm(_clock, hold: widget.hold);
    _armed = null;
    _asking = false;
    _asked = null;
    _question = null;
    _note = note;
    if (_ticker.isActive) _ticker.stop();
  }

  void _dropEverythingIfBusy() {
    if (!_hold.holding && !_asking) return;
    if (!mounted) return;
    setState(() => _dropEverything(Words.holdAway));
  }

  bool get _inFront {
    final state = WidgetsBinding.instance.lifecycleState;
    if (state != null && state != AppLifecycleState.resumed) return false;
    final route = ModalRoute.of(context);
    return route == null || route.isCurrent;
  }

  /// A completed hold: checked once more, then the callback from when the finger went
  /// down is called, once.
  void _fire() {
    _forgetOldPointers();
    final run = _armed;
    final ok = mounted && _on && run != null && _pointers.length == 1 && !_crowded && _inFront;
    setState(() => _dropEverything(ok ? null : Words.holdAway));
    if (ok) run();
  }

  void _onTick(Duration _) {
    if (_asking && _askExpired) {
      setState(() => _closeQuestion(Words.holdAskExpired));
    }
    if (_hold.tick()) {
      _fire();
      return;
    }
    if (!_hold.holding && !_asking && _ticker.isActive) _ticker.stop();
    setState(() {});
  }

  bool _inside(Offset globalPosition) {
    final box = _boxKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return false;
    return (Offset.zero & box.size).contains(box.globalToLocal(globalPosition));
  }

  void _down(PointerDownEvent e) {
    _forgetOldPointers();
    final others = _pointers.isNotEmpty;
    _pointers[e.pointer] = _clock.elapsed;
    if (!_on) return;
    if (others || _crowded) {
      // A second finger or a palm: whatever was running is spoiled, and nothing starts
      // until every finger has lifted.
      final was = _hold.holding;
      _crowded = true;
      _hold = HoldToConfirm(_clock, hold: widget.hold);
      _armed = null;
      setState(() {
        if (was) _note = Words.holdCancelled;
      });
      return;
    }
    if (!_inFront) return;
    _hold.pointerDown(e.pointer);
    _armed = widget.onConfirmed;
    if (!_ticker.isActive) _ticker.start();
    setState(() => _note = null);
  }

  void _move(PointerMoveEvent e) {
    if (_pointers.containsKey(e.pointer)) _pointers[e.pointer] = _clock.elapsed;
    if (!_on) return;
    final was = _hold.holding;
    _hold.pointerMove(e.pointer, inside: _inside(e.position));
    if (was && !_hold.holding) setState(() => _note = Words.holdCancelled);
  }

  void _lifted(int pointer) {
    _pointers.remove(pointer);
    if (_pointers.isEmpty) _crowded = false;
  }

  void _up(PointerUpEvent e) {
    final was = _hold.holding;
    // Lifting exactly as the time is up, before a frame has ticked, still counts.
    final done = _on && !_crowded && _hold.pointerUp(e.pointer);
    if (done) {
      _fire();
      _lifted(e.pointer);
      return;
    }
    _lifted(e.pointer);
    if (!mounted) return;
    setState(() {
      if (was && _on) _note = Words.holdLetGo;
    });
  }

  void _cancel(PointerCancelEvent e) {
    // The system took the touch away (a scroll, a call): never a confirmation.
    _hold = HoldToConfirm(_clock, hold: widget.hold);
    _armed = null;
    // When the system takes one touch it may take others without saying so.
    _forgetPointers();
    if (mounted) setState(() {});
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    final key = event.logicalKey;
    final isPressKey = key == LogicalKeyboardKey.enter ||
        key == LogicalKeyboardKey.numpadEnter ||
        key == LogicalKeyboardKey.space;
    if (!isPressKey) return KeyEventResult.ignored;
    // A key never confirms. Letting it go, once, only asks.
    if (event is KeyDownEvent) {
      _keyDown = true;
    } else if (event is KeyUpEvent && _keyDown) {
      _keyDown = false;
      _ask(assistive: false);
    }
    return KeyEventResult.handled;
  }

  void _ask({required bool assistive}) {
    if (!_on || _asking || !_inFront) return;
    setState(() {
      _dropEverything(null);
      _asking = true;
      _askedAssistive = assistive;
      _askActivity = _clock.elapsed;
      _asked = widget.onConfirmed;
      _question = OpenQuestion(widget.control)..follow(widget.level);
      _questionHadFocus = false;
    });
    if (!_ticker.isActive) _ticker.start();
    // The focus goes to No, so the key that asked cannot also answer Yes.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _asking) _noFocus.requestFocus();
    });
  }

  /// Closes the question with nothing done. Call inside setState.
  void _closeQuestion(String? note) {
    _asking = false;
    _asked = null;
    _question = null;
    _note = note;
  }

  void _answerNo() {
    setState(() => _closeQuestion(null));
    _focus.requestFocus();
  }

  /// Yes, from the keyboard or a screen reader only.
  void _answerYes() {
    final run = _asked;
    final question = _question?..follow(widget.level);
    // The time is checked here against the clock itself, not left to the ticker, which
    // does not run while this part of the screen is hidden.
    final inTime = !_askExpired;
    final ok = _asking &&
        inTime &&
        _on &&
        run != null &&
        _inFront &&
        (question?.mayConfirm ?? false);
    final note = ok
        ? null
        : !inTime
            ? Words.holdAskExpired
            : question?.line ?? Words.holdAskClosed;
    setState(() => _dropEverything(note));
    if (ok) run();
  }

  void _questionFocus(bool has) {
    if (has) {
      _questionHadFocus = true;
      _askTouched();
    } else if (_asking && _questionHadFocus) {
      setState(() => _closeQuestion(Words.holdAskClosed));
    }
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
        : !_state.enabled
            ? Words.controlOff
            : holding
                ? Words.holdKeepHolding
                : Words.holdHint(seconds);
    final line = _state.enabled ? _state.line : null;

    final button = Semantics(
      container: true,
      button: true,
      enabled: _on,
      focusable: true,
      focused: _focused,
      label: [widget.label, under].join(Words.pause),
      hint: [widget.sentence, ?line, Words.holdWithoutAFinger].join(Words.space),
      onTap: _on && !_asking ? () => _ask(assistive: true) : null,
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
              // In a place of limited height the button must not change size when the
              // hint changes under a finger: room is kept for both hints.
              detailAlso: widget.fitWords
                  ? (holding ? Words.holdHint(seconds) : Words.holdKeepHolding)
                  : null,
              stateWord: _on ? null : under,
              stateShape: widget.waiting ? AiredShape.dots : AiredShape.cross,
              shape: widget.kind == BigButtonKind.danger ? AiredShape.square : null,
              colour: tone.fg,
            ),
          ),
        ),
      ),
    );

    final words = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SizedBox(height: look.gap * 0.5),
        Text(widget.sentence, style: look.body),
        if (line != null) Text(line, style: look.small),
        if (widget.fitWords)
          // One line is always kept for the note, so that a note coming or going can
          // never move the button (a new hold clears the note under the finger).
          Stack(
            children: [
              ExcludeSemantics(
                child: Opacity(
                  opacity: 0,
                  child: RichText(
                    text: TextSpan(text: Words.holdCancelled, style: look.small),
                    maxLines: 1,
                    softWrap: false,
                    overflow: TextOverflow.clip,
                    textScaler: MediaQuery.textScalerOf(context),
                  ),
                ),
              ),
              if (_note != null)
                Positioned.fill(
                  child: FittedBox(
                    fit: BoxFit.scaleDown,
                    alignment: Alignment.centerLeft,
                    child: Semantics(
                      liveRegion: true,
                      child: Text(
                        _note!,
                        maxLines: 1,
                        softWrap: false,
                        style: look.small.copyWith(color: c.text),
                      ),
                    ),
                  ),
                ),
            ],
          )
        else if (_note != null)
          Semantics(
            liveRegion: true,
            child: Text(_note!, style: look.small.copyWith(color: c.text)),
          ),
        if (_asking) ...[
          SizedBox(height: look.gap),
          Semantics(
            liveRegion: true,
            label: Words.holdAskSpoken(widget.label, widget.sentence),
            onDidGainAccessibilityFocus: _askTouched,
            excludeSemantics: true,
            child: Text(Words.holdAsk(widget.label), style: look.body),
          ),
          SizedBox(height: look.gap),
          Focus(
            canRequestFocus: false,
            skipTraversal: true,
            onFocusChange: _questionFocus,
            onKeyEvent: (_, _) {
              // Any key inside the question (Tab between No and Yes) restarts the limit.
              _askTouched();
              return KeyEventResult.ignored;
            },
            child: Wrap(
              spacing: look.gap,
              runSpacing: look.gap,
              children: [
                BigButton.local(
                  label: Words.no,
                  focusNode: _noFocus,
                  onAccessibilityFocus: _askTouched,
                  onPressed: _answerNo,
                ),
                Listener(
                  onPointerDown: (_) => setState(() => _note = Words.holdYesNeedsHold),
                  child: BigButton(
                    label: Words.holdYes(widget.label),
                    kind: widget.kind,
                    control: widget.control,
                    level: widget.level,
                    pointer: false,
                    onAccessibilityFocus: _askTouched,
                    onPressed: _answerYes,
                  ),
                ),
              ],
            ),
          ),
        ],
      ],
    );
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        button,
        if (!widget.fitWords)
          words
        else
          Flexible(
            child: LayoutBuilder(
              builder: (context, box) => FittedBox(
                fit: BoxFit.scaleDown,
                alignment: Alignment.topLeft,
                child: SizedBox(width: box.maxWidth, child: words),
              ),
            ),
          ),
      ],
    );
  }
}
