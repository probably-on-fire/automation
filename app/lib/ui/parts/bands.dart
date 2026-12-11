import 'package:flutter/widgets.dart';

import '../../core/live/freshness.dart';
import '../../core/live/screen_rules.dart';
import '../../core/models/alarm.dart';
import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'big_button.dart';
import 'shape_mark.dart';

/// What one full-width band says (design 8.0). Only one band shows at a time: the one with
/// the lowest [rank] wins ([TopBand]).
class BandSpec {
  const BandSpec({
    required this.rank,
    required this.signal,
    required this.shape,
    required this.sentences,
    this.onOpen,
    this.actionLabel,
    this.onAction,
  });

  /// 1. Red: the station is stopped.
  const BandSpec.stopped()
      : this(
          rank: 1,
          signal: Signal.urgent,
          shape: AiredShape.square,
          sentences: const [Words.bandStopped],
        );

  /// 2. Red: an urgent alarm's headline, in Aired's own words (for example the alarm that
  /// says the station is on its fallback audio). Tapping opens the alarms.
  BandSpec.urgentAlarm(Alarm alarm, {VoidCallback? onOpen})
      : this(
          rank: 2,
          signal: Signal.urgent,
          shape: AiredShape.triangle,
          sentences: [Words.bandUrgent(alarm.happened ?? alarm.text)],
          onOpen: onOpen,
        );

  /// 5. Blue: the station is in live assist.
  const BandSpec.liveAssist()
      : this(
          rank: 5,
          signal: Signal.note,
          shape: AiredShape.dot,
          sentences: const [Words.bandLiveAssist],
        );

  /// 6. Blue: a remote is on air.
  BandSpec.remoteOnAir(String who)
      : this(
          rank: 6,
          signal: Signal.note,
          shape: AiredShape.dot,
          sentences: [Words.bandRemoteOnAir(who)],
        );

  /// 3 and 4. Amber: the picture is old, or Aired is starting. Null when the staleness
  /// state asks for no band (live, slow, signed out). What it says is the app core's
  /// [DisplayRules]: this only lays the words out.
  ///
  /// [asOf] is the station time the picture was made, already in words. [address] is where
  /// this screen looks for Aired, for the reason after a long time. [safeBoardAddress] is
  /// given only on the station PC.
  static BandSpec? forFreshness(
    FreshnessReading reading, {
    String? asOf,
    required String address,
    String relaySince = '',
    String? safeBoardAddress,
    VoidCallback? onTryNow,
  }) {
    final rules = DisplayRules.of(reading.level);
    if (!rules.amberBand) return null;
    final starting = reading.level == Freshness.starting;
    final reason = reading.reason;
    return BandSpec(
      rank: starting ? 4 : 3,
      signal: Signal.caution,
      shape: AiredShape.ring,
      sentences: [
        if (starting)
          Words.starting
        else if (rules.showAsOf && asOf != null)
          Words.bandNotLiveAsOf(asOf)
        else
          Words.bandNotLive,
        // The band always carries this (contract 8.2).
        Words.losingThisScreen,
        if (rules.showReason && reason != null)
          Words.sentence(reasonSentence(reason, address: address, relaySince: relaySince)),
        if (rules.showReason && safeBoardAddress != null) Words.onStationPc(safeBoardAddress),
      ],
      actionLabel: rules.offerTryNow && onTryNow != null ? Words.tryNow : null,
      onAction: rules.offerTryNow ? onTryNow : null,
    );
  }

  final int rank;
  final Signal signal;
  final AiredShape shape;

  /// The band's sentences, in order. The first begins with the state in capitals.
  final List<String> sentences;

  /// Opening what the band is about (an urgent alarm opens the alarms): tapping the band
  /// anywhere, or the **Open the alarms** button in it, which a keyboard can reach.
  final VoidCallback? onOpen;
  final String? actionLabel;
  final VoidCallback? onAction;
}

/// The one band that shows above everything: the highest in the design's list among
/// [bands] (nulls are skipped), or nothing.
class TopBand extends StatelessWidget {
  const TopBand({super.key, required this.bands});
  final List<BandSpec?> bands;

  /// The band that wins, or null.
  static BandSpec? pick(List<BandSpec?> bands) {
    BandSpec? best;
    for (final b in bands) {
      if (b != null && (best == null || b.rank < best.rank)) best = b;
    }
    return best;
  }

  @override
  Widget build(BuildContext context) {
    final best = pick(bands);
    return best == null ? const SizedBox.shrink() : Band(best);
  }
}

/// A full-width band: a shape, its sentences, and at most one button. Steady: it never
/// flashes (design 15). A screen reader is told when it appears or changes.
class Band extends StatelessWidget {
  const Band(this.spec, {super.key});
  final BandSpec spec;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final tone = look.colours.signal(spec.signal);
    final text = spec.sentences.join(Words.space);
    final open = spec.onOpen;

    Widget words = Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          padding: const EdgeInsets.only(top: 3),
          child: ShapeMark(spec.shape, colour: tone.fg),
        ),
        SizedBox(width: look.gap),
        Expanded(
          child: Text(
            text,
            style: look.body.copyWith(color: tone.fg, fontWeight: FontWeight.w700),
          ),
        ),
      ],
    );
    words = Semantics(
      container: true,
      liveRegion: true,
      label: text,
      excludeSemantics: true,
      child: words,
    );
    final action = spec.actionLabel;
    Widget inside = Padding(
      padding: EdgeInsets.symmetric(horizontal: look.pad, vertical: look.gap),
      child: open == null && action == null
          ? words
          : Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                words,
                SizedBox(height: look.gap),
                // Neither button acts on the station: one opens a screen, one reconnects.
                Wrap(
                  spacing: look.gap,
                  runSpacing: look.gap,
                  children: [
                    if (open != null) BigButton.local(label: Words.bandOpen, onPressed: open),
                    if (action != null) BigButton.local(label: action, onPressed: spec.onAction),
                  ],
                ),
              ],
            ),
    );
    if (open != null) {
      // A finger may also tap anywhere on the band; the button is the keyboard's way in.
      inside = MouseRegion(
        cursor: SystemMouseCursors.click,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          excludeFromSemantics: true,
          onTap: open,
          child: inside,
        ),
      );
    }

    return DecoratedBox(
      decoration: BoxDecoration(
        color: tone.bg,
        border: Border(bottom: BorderSide(color: tone.edge, width: look.edge)),
      ),
      child: inside,
    );
  }
}
