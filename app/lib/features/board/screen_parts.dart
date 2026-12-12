import 'dart:async';

import 'package:flutter/widgets.dart';

import '../../core/live/freshness.dart';
import '../../core/live/screen_rules.dart';
import '../../core/models/status.dart';
import '../../core/time/clock.dart';
import '../../ui/parts/bands.dart';
import '../../ui/parts/big_button.dart';
import '../../ui/parts/shape_mark.dart';
import '../../ui/theme/aired_theme.dart';
import '../../words/words.dart';
import 'board_view.dart';
import 'board_words.dart';
import 'station_session.dart';

/// Rebuilds its child whenever the station's picture may have changed: on every event of
/// the live connection, and on a steady tick, because a picture ages with no event at all.
/// The staleness reading always comes from the session's one connection.
///
/// - The tick does nothing when the connection spoke within the last tick: a live screen
///   is redrawn by Aired's own four messages a second, not eight times.
/// - With [only], the child is rebuilt only when what [only] picks out has changed (the
///   staleness level, say), so a long list is not rebuilt four times a second.
class SessionBuilder extends StatefulWidget {
  const SessionBuilder({
    super.key,
    required this.session,
    required this.builder,
    this.also,
    this.only,
  });

  /// How often a screen looks again with nothing heard: four times a second, the pace of
  /// Aired's own status.
  static const Duration tick = Duration(milliseconds: 250);

  final StationSession session;

  /// Something else whose changes also redraw the screen (the board's controller).
  final Listenable? also;

  /// What this part depends on. Null: everything (rebuilt on every event and tick).
  final Object? Function(FreshnessReading reading, StationStatus? status)? only;
  final Widget Function(BuildContext context, FreshnessReading reading, StationStatus? status)
      builder;

  @override
  State<SessionBuilder> createState() => _SessionBuilderState();
}

class _SessionBuilderState extends State<SessionBuilder> {
  StreamSubscription<void>? _changes;
  CancelScheduled? _tick;
  Duration? _heardAt;
  Object? _picked;

  @override
  void initState() {
    super.initState();
    _listen();
  }

  void _listen() {
    _changes = widget.session.connection.changes.listen((_) {
      _heardAt = widget.session.clock.elapsed;
      _again();
    });
    _tick = widget.session.scheduler.every(SessionBuilder.tick, () {
      final heard = _heardAt;
      if (heard != null && widget.session.clock.elapsed - heard < SessionBuilder.tick) return;
      _again();
    });
    widget.also?.addListener(_redraw);
  }

  void _unlisten(SessionBuilder from) {
    unawaited(_changes?.cancel());
    _tick?.call();
    from.also?.removeListener(_redraw);
  }

  @override
  void didUpdateWidget(SessionBuilder old) {
    super.didUpdateWidget(old);
    if (old.session != widget.session || old.also != widget.also) {
      _unlisten(old);
      _listen();
    }
  }

  @override
  void dispose() {
    _unlisten(widget);
    super.dispose();
  }

  Object? _pick() {
    final connection = widget.session.connection;
    return widget.only?.call(connection.freshness, connection.lastStatus);
  }

  void _again() {
    if (!mounted) return;
    if (widget.only != null && _pick() == _picked) return;
    setState(() {});
  }

  void _redraw() {
    if (mounted) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final connection = widget.session.connection;
    _picked = _pick();
    return widget.builder(context, connection.freshness, connection.lastStatus);
  }
}

/// What every screen of a station knows about "now": the picture, how fresh it is, and the
/// station's own clock. Made once per build and handed down.
class StationMoment {
  StationMoment(this.session, this.reading, this.status)
      : rules = DisplayRules.of(reading.level),
        zone = stationZone(status);

  final StationSession session;
  final FreshnessReading reading;
  final StationStatus? status;
  final DisplayRules rules;
  final ({Duration offset, bool known}) zone;

  Freshness get level => reading.level;

  /// How far the picture has moved on since Aired made it, while it may be acted on; zero
  /// once it is not live (then everything shows the moment it was last right).
  Duration get movedOn =>
      rules.countdownsRun ? Duration(milliseconds: reading.ageMs ?? 0) : Duration.zero;

  /// Aired's own time now (never the device's): the picture's time moved on by its age.
  DateTime? get stationNowUtc => status?.time?.instant.add(movedOn);

  /// The time the picture was made, in the station's words, for "as of (time)".
  String? get asOfWords {
    final at = reading.asOf;
    return at == null ? null : clock(at.instant, seconds: true);
  }

  /// A time of day in the station's zone; says UTC when the zone is not known.
  String clock(DateTime utc, {bool seconds = false}) => BoardWords.stationTime(
        stationClock(utc, zone.offset, seconds: seconds),
        utcOnly: !zone.known,
      );

  /// The amber band for this staleness level (or none), with **Try now** wired.
  BandSpec? get freshnessBand => BandSpec.forFreshness(
        reading,
        asOf: asOfWords,
        address: session.address.text,
        safeBoardAddress: session.onThisPc ? session.address.safeBoard : null,
        onTryNow: session.connection.tryNow,
      );
}

/// The top line of every screen (design 8.0): the station, the connection mark in a word
/// and a shape, the station's own time, and the screen's own buttons.
class StationHeader extends StatelessWidget {
  const StationHeader({super.key, required this.moment, this.title, this.actions = const []});

  final StationMoment moment;

  /// The screen's name, on screens other than the board ("Alarms").
  final String? title;
  final List<Widget> actions;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final (String word, AiredShape shape) = switch (moment.level) {
      Freshness.live => (BoardWords.liveWord, AiredShape.dot),
      Freshness.slow => (BoardWords.slowWord, AiredShape.half),
      _ => (BoardWords.notLiveWord, AiredShape.ring),
    };
    final now = moment.stationNowUtc;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: c.surface,
        border: Border(bottom: BorderSide(color: c.line, width: look.edge)),
      ),
      child: Padding(
        padding: EdgeInsets.symmetric(horizontal: look.pad, vertical: look.gap * 0.75),
        child: Wrap(
          spacing: look.pad,
          runSpacing: look.gap * 0.5,
          crossAxisAlignment: WrapCrossAlignment.center,
          alignment: WrapAlignment.spaceBetween,
          children: [
            Semantics(
              header: true,
              child: Text(
                title == null
                    ? moment.session.stationName
                    : [title!, moment.session.stationName].join(Words.pause),
                style: look.state,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
              ),
            ),
            Semantics(
              container: true,
              // Not announced by itself: a link that flickers between LIVE and SLOW would
              // talk all day. Going not live is announced by the band.
              label: word,
              excludeSemantics: true,
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  ShapeMark(shape, colour: c.text),
                  SizedBox(width: look.gap * 0.5),
                  Flexible(child: Text(word, style: look.state)),
                ],
              ),
            ),
            if (now != null && !moment.rules.movingThingsRemoved)
              Text(
                moment.rules.showAsOf
                    ? Words.asOf(moment.clock(now, seconds: true))
                    : moment.clock(now, seconds: true),
                style: look.state.copyWith(
                  fontFeatures: const [FontFeature.tabularFigures()],
                  color: moment.rules.greyed ? c.muted : c.text,
                ),
              ),
            ...actions,
          ],
        ),
      ),
    );
  }
}

/// The frame of a screen (design 8: "the top band and the main controls stay fixed, the
/// rest scrolls").
///
/// - [band] is always fixed at the top.
/// - [fixed] is a strip at the bottom that can **never** scroll away, at any window size or
///   text size: the board puts STOP and BACK TO LOG there (design 9.1: an emergency stop
///   must not be hidden). When there is not room for it at its natural size it is drawn
///   smaller, down to what fits in two fifths of the height; it is never cut off.
/// - Where there is room, [header] stays fixed too and [footer] (the other controls) is
///   fixed as well: beside the strip on a wide screen, above it on a narrower one. On a phone, a short window or with very large text, the header, the
///   body and the footer scroll as one page between the band and the strip.
/// - The middle is either [body], or a lazy list ([itemCount], [itemBuilder]) that builds
///   only the rows on screen.
class AiredPage extends StatelessWidget {
  const AiredPage({
    super.key,
    required this.header,
    this.body,
    this.band,
    this.footer,
    this.fixed,
    this.itemCount,
    this.itemBuilder,
  }) : assert((body == null) != (itemBuilder == null)); // a body or a list, not both

  final Widget header;
  final Widget? band;
  final Widget? body;
  final Widget? footer;
  final Widget? fixed;
  final int? itemCount;
  final Widget Function(BuildContext context, int index)? itemBuilder;

  /// The middle of the page (what scrolls), for tests to measure.
  static const Key middleKey = ValueKey<String>('aired-page-middle'); // not shown

  /// Wider than this, a screen lays out side by side (design 8: Wide).
  static const double wideFrom = 900;

  /// Narrower than this (a phone), or shorter than [shortBelow] times the text size, the
  /// header and the footer scroll with the body.
  static const double smallBelow = 600;
  static const double shortBelow = 560;

  /// Between a phone and a wide screen (a tablet upright), the footer and the strip are
  /// fixed one above the other, which needs this much height.
  static const double tallFrom = 760;

  /// The most of the height each fixed part may take. In every layout they leave the
  /// middle (what is on air) at least three tenths of the height; a part that needs more
  /// scrolls inside itself, except the strip, whose words are drawn smaller.
  static const double headerShare = 0.15;
  static const double bandShare = 0.15;

  /// A tablet upright: the footer above the strip.
  static const double footerShare = 0.2;
  static const double fixedShare = 0.2;

  /// A wide screen: the footer and the strip share one fixed area, side by side.
  static const double controlsShare = 0.4;
  static const double stripWidthShare = 0.4;

  /// A small screen: only the band and the strip are fixed.
  static const double bandShareSmall = 0.2;
  static const double fixedShareSmall = 0.5;
  static const double bandShareVerySmall = 0.15;
  static const double fixedShareVerySmall = 0.55;

  /// The text size inside the fixed strip: the person's own ([chosen]), but no more than
  /// the window has room for, and never below the ordinary size because of this.
  static double stripTextScale(double chosen, Size window) {
    final room = [window.height / 520, window.width / 300].reduce((a, b) => a < b ? a : b);
    final most = room < 1 ? 1.0 : room;
    return chosen < most ? chosen : most;
  }

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final foot = footer;
    final top = band;
    final strip = fixed;
    final list = itemBuilder;
    final scale = MediaQuery.textScalerOf(context).scale(1);
    Widget controls(Widget child) => DecoratedBox(
          decoration: BoxDecoration(
            color: look.colours.surface,
            border: Border(top: BorderSide(color: look.colours.line, width: look.edge)),
          ),
          child: child,
        );
    return ColoredBox(
      color: look.colours.page,
      child: SafeArea(
        child: LayoutBuilder(
          builder: (context, box) {
            final small = box.maxWidth < smallBelow ||
                box.maxHeight < (box.maxWidth >= wideFrom ? shortBelow : tallFrom) * scale;
            // The strip, [wide] wide and at most [high] high. Never scrolled, never cut
            // off, and its buttons never drawn smaller than the design's size: the strip
            // lays itself out inside this height, and the words under its buttons are
            // what give way (see the board's strip). Where the window is too small for
            // the chosen text size, the strip's text is set smaller (never below the
            // ordinary size).
            Widget stripBox(Widget strip, {required double wide, required double high}) =>
                ConstrainedBox(
                  constraints: BoxConstraints(maxHeight: high),
                  child: Padding(
                    padding: EdgeInsets.symmetric(
                      horizontal: look.pad,
                      vertical: look.gap * 0.75,
                    ),
                    child: MediaQuery(
                      data: MediaQuery.of(context).copyWith(
                        textScaler: TextScaler.linear(
                          stripTextScale(scale, Size(wide, box.maxHeight)),
                        ),
                      ),
                      child: strip,
                    ),
                  ),
                );
            final sideBySide = !small && box.maxWidth >= wideFrom && foot != null;
            final Widget? bottom = strip == null || sideBySide
                ? null
                : controls(
                    stripBox(
                      strip,
                      wide: box.maxWidth,
                      high: box.maxHeight *
                          (!small
                              ? fixedShare
                              : box.maxHeight < 480
                                  ? fixedShareVerySmall
                                  : fixedShareSmall),
                    ),
                  );
            final Widget? bandBox = top == null
                ? null
                : ConstrainedBox(
                    constraints: BoxConstraints(
                      maxHeight: box.maxHeight *
                          (!small
                              ? bandShare
                              : box.maxHeight < 480
                                  ? bandShareVerySmall
                                  : bandShareSmall),
                    ),
                    child: SingleChildScrollView(child: top),
                  );
            if (small) {
              final Widget middle;
              if (list != null) {
                middle = ListView.builder(
                  itemCount: itemCount! + 1,
                  itemBuilder: (context, i) => i == 0
                      ? header
                      : Padding(
                          padding: EdgeInsets.symmetric(horizontal: look.pad),
                          child: list(context, i - 1),
                        ),
                );
              } else {
                middle = SingleChildScrollView(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      header,
                      Padding(padding: EdgeInsets.all(look.pad), child: body),
                      if (foot != null)
                        controls(Padding(padding: EdgeInsets.all(look.pad), child: foot)),
                    ],
                  ),
                );
              }
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  ?bandBox,
                  Expanded(child: KeyedSubtree(key: middleKey, child: middle)),
                  ?bottom,
                ],
              );
            }
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                ConstrainedBox(
                  constraints: BoxConstraints(maxHeight: box.maxHeight * headerShare),
                  child: SingleChildScrollView(child: header),
                ),
                ?bandBox,
                Expanded(
                  child: KeyedSubtree(
                    key: middleKey,
                    child: list != null
                        ? ListView.builder(
                            padding: EdgeInsets.all(look.pad),
                            itemCount: itemCount,
                            itemBuilder: list,
                          )
                        : SingleChildScrollView(
                            padding: EdgeInsets.all(look.pad),
                            child: body,
                          ),
                  ),
                ),
                if (foot != null && strip != null && sideBySide)
                  // A wide screen: all the controls in one fixed area, the on-air ones
                  // on the left and the strip on the right.
                  controls(
                    ConstrainedBox(
                      constraints: BoxConstraints(maxHeight: box.maxHeight * controlsShare),
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Expanded(
                            child: SingleChildScrollView(
                              padding: EdgeInsets.all(look.pad),
                              child: foot,
                            ),
                          ),
                          SizedBox(
                            width: box.maxWidth * stripWidthShare,
                            child: stripBox(
                              strip,
                              wide: box.maxWidth * stripWidthShare,
                              high: box.maxHeight * controlsShare,
                            ),
                          ),
                        ],
                      ),
                    ),
                  )
                else if (foot != null)
                  controls(
                    ConstrainedBox(
                      // The controls never take the whole screen, however large the text.
                      constraints: BoxConstraints(maxHeight: box.maxHeight * footerShare),
                      child: SingleChildScrollView(
                        padding: EdgeInsets.all(look.pad),
                        child: foot,
                      ),
                    ),
                  ),
                ?bottom,
              ],
            );
          },
        ),
      ),
    );
  }
}

/// A card with a small capital heading: ON AIR, NEXT.
class Panel extends StatelessWidget {
  const Panel({super.key, this.heading, required this.child});
  final String? heading;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    return DecoratedBox(
      decoration: BoxDecoration(
        color: look.colours.surface,
        border: Border.all(color: look.colours.line, width: look.edge),
        borderRadius: BorderRadius.circular(look.radius),
      ),
      child: Padding(
        padding: EdgeInsets.all(look.pad),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (heading != null) ...[
              Semantics(header: true, child: Text(heading!, style: look.heading)),
              SizedBox(height: look.gap * 0.5),
            ],
            child,
          ],
        ),
      ),
    );
  }
}

/// How far through an item: a bar, with the figures beside it in words ("1:52 gone, 2:07
/// left"). The bar is in the text colour, so it reads without colour.
class ProgressBar extends StatelessWidget {
  const ProgressBar({super.key, required this.gone, required this.length});

  final Duration gone;
  final Duration length;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final total = length.inMilliseconds;
    final done = gone.inMilliseconds.clamp(0, total < 0 ? 0 : total);
    final part = total <= 0 ? 0.0 : done / total;
    final goneWords = Words.clockDuration(Duration(milliseconds: done));
    final leftWords = Words.clockDuration(Duration(milliseconds: total - done));
    return Semantics(
      container: true,
      value: BoardWords.progressSpoken(goneWords, leftWords),
      excludeSemantics: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(
            height: 14,
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: c.meterTrack,
                border: Border.all(color: c.line, width: 1),
              ),
              child: FractionallySizedBox(
                alignment: Alignment.centerLeft,
                widthFactor: part,
                child: ColoredBox(color: c.meterFill),
              ),
            ),
          ),
          SizedBox(height: look.gap * 0.5),
          Wrap(
            spacing: look.pad,
            alignment: WrapAlignment.spaceBetween,
            children: [
              Text(BoardWords.gone(goneWords), style: look.body),
              Text(BoardWords.left(leftWords), style: look.state),
            ],
          ),
        ],
      ),
    );
  }
}

/// The full screen for a key Aired no longer knows (design 11.4): no controls at all.
class SignedOutScreen extends StatelessWidget {
  const SignedOutScreen({super.key, required this.station, required this.onPairAgain});
  final String station;
  final VoidCallback onPairAgain;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    return ColoredBox(
      color: look.colours.page,
      child: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: EdgeInsets.all(look.pad * 2),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 560),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Semantics(
                    liveRegion: true,
                    child: Text(Words.signedOut(station), style: look.state),
                  ),
                  SizedBox(height: look.gap),
                  Text(Words.losingThisScreen, style: look.body),
                  SizedBox(height: look.pad),
                  BigButton.local(label: Words.pairAgain, onPressed: onPairAgain, autofocus: true),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
