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
class SessionBuilder extends StatefulWidget {
  const SessionBuilder({super.key, required this.session, required this.builder, this.also});

  /// How often a screen looks again with nothing heard: four times a second, the pace of
  /// Aired's own status.
  static const Duration tick = Duration(milliseconds: 250);

  final StationSession session;

  /// Something else whose changes also redraw the screen (the board's controller).
  final Listenable? also;
  final Widget Function(BuildContext context, FreshnessReading reading, StationStatus? status)
      builder;

  @override
  State<SessionBuilder> createState() => _SessionBuilderState();
}

class _SessionBuilderState extends State<SessionBuilder> {
  StreamSubscription<void>? _changes;
  CancelScheduled? _tick;

  @override
  void initState() {
    super.initState();
    _listen();
  }

  void _listen() {
    _changes = widget.session.connection.changes.listen((_) => _again());
    _tick = widget.session.scheduler.every(SessionBuilder.tick, _again);
    widget.also?.addListener(_again);
  }

  void _unlisten(SessionBuilder from) {
    unawaited(_changes?.cancel());
    _tick?.call();
    from.also?.removeListener(_again);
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

  void _again() {
    if (mounted) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final connection = widget.session.connection;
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
              liveRegion: true,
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

/// The frame of a screen: the header, the one band, what scrolls, and what stays fixed at
/// the bottom (design 8: "the top band and the main controls stay fixed, the rest scrolls").
class AiredPage extends StatelessWidget {
  const AiredPage({
    super.key,
    required this.header,
    required this.body,
    this.band,
    this.footer,
  });

  final Widget header;
  final Widget? band;
  final Widget body;
  final Widget? footer;

  /// Wider than this, a screen lays out side by side (design 8: Wide).
  static const double wideFrom = 900;

  /// Narrower than this (a phone), or shorter than [shortBelow] times the text size, only
  /// the band stays fixed and the rest scrolls as one page.
  static const double smallBelow = 600;
  static const double shortBelow = 700;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final foot = footer;
    final top = band;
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
            // A phone, or a short window, or very large text: there is not room to keep
            // both the header and the controls fixed. Then only the band stays fixed (it
            // is the warning), and everything else scrolls as one page.
            final small =
                box.maxWidth < smallBelow || box.maxHeight < shortBelow * scale;
            if (small) {
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  if (top != null)
                    ConstrainedBox(
                      constraints: BoxConstraints(maxHeight: box.maxHeight * 0.45),
                      child: SingleChildScrollView(child: top),
                    ),
                  Expanded(
                    child: SingleChildScrollView(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          header,
                          Padding(padding: EdgeInsets.all(look.pad), child: body),
                          if (foot != null)
                            controls(Padding(padding: EdgeInsets.all(look.pad), child: foot)),
                        ],
                      ),
                    ),
                  ),
                ],
              );
            }
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                header,
                ?top,
                Expanded(
                  child: SingleChildScrollView(
                    padding: EdgeInsets.all(look.pad),
                    child: body,
                  ),
                ),
                if (foot != null)
                  controls(
                    ConstrainedBox(
                      // The controls never take the whole screen, however large the text.
                      constraints: BoxConstraints(maxHeight: box.maxHeight * 0.5),
                      child: SingleChildScrollView(
                        padding: EdgeInsets.all(look.pad),
                        child: foot,
                      ),
                    ),
                  ),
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
