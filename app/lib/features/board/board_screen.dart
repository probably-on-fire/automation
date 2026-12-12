import 'package:flutter/widgets.dart';

import '../../core/commands/command_sender.dart';
import '../../core/live/freshness.dart';
import '../../core/live/screen_rules.dart';
import '../../core/models/status.dart';
import '../../ui/parts/alarm_card.dart';
import '../../ui/parts/bands.dart';
import '../../ui/parts/big_button.dart';
import '../../ui/parts/controls_off.dart';
import '../../ui/parts/countdown.dart';
import '../../ui/parts/hold_to_confirm.dart';
import '../../ui/parts/level_meter.dart';
import '../../ui/parts/shape_mark.dart';
import '../../ui/parts/summary_line.dart';
import '../../ui/theme/aired_theme.dart';
import '../../words/words.dart';
import 'board_controller.dart';
import 'board_view.dart';
import 'board_words.dart';
import 'screen_parts.dart';
import 'station_session.dart';

/// The on-air board in Simple mode (design 8.1, 10): what is really on air, what is next,
/// the countdown and the level; Aired's one summary sentence; the alarms in three
/// sentences; and the controls, which go through [BoardController] to the app core's
/// command sender and nowhere else.
///
/// How fresh the picture is comes from the session's one staleness state; this screen only
/// obeys `DisplayRules` and the controls' own rule.
class BoardScreen extends StatelessWidget {
  const BoardScreen({
    super.key,
    required this.session,
    required this.controller,
    required this.onOpenAlarms,
    required this.onOpenMenu,
    required this.onPairAgain,
  });

  final StationSession session;
  final BoardController controller;
  final VoidCallback onOpenAlarms;
  final VoidCallback onOpenMenu;
  final VoidCallback onPairAgain;

  @override
  Widget build(BuildContext context) {
    return SessionBuilder(
      session: session,
      also: controller,
      builder: (context, reading, status) {
        final moment = StationMoment(session, reading, status);
        if (moment.rules.fullScreenSignedOut) {
          return SignedOutScreen(station: session.stationName, onPairAgain: onPairAgain);
        }
        controller.follow(reading.level, status);
        final alarms = status?.alarms ?? const [];
        final headline = status == null ? null : Headline.of(status);
        final urgent = bandAlarm(alarms);
        final alarmLabel = alarmButtonLabel(alarms);
        return AiredPage(
          header: StationHeader(
            moment: moment,
            actions: [
              if (alarmLabel != null)
                BigButton.local(
                  label: alarmLabel,
                  // An old count is not the present: it says when it was right.
                  detail: moment.rules.showAsOf && moment.asOfWords != null
                      ? Words.asOf(moment.asOfWords!)
                      : null,
                  shape: urgent != null ? AiredShape.triangle : AiredShape.diamond,
                  onPressed: onOpenAlarms,
                ),
              BigButton.local(label: BoardWords.menu, onPressed: onOpenMenu),
            ],
          ),
          band: TopBand(
            bands: [
              // An old picture's "stopped" and alarms are not shown as the present.
              if (moment.level.isLive && status != null && status.stopped)
                const BandSpec.stopped(),
              if (moment.level.isLive && urgent != null)
                BandSpec.urgentAlarm(urgent, onOpen: onOpenAlarms),
              moment.freshnessBand,
            ],
          ),
          body: _BoardBody(moment: moment, headline: headline, onOpenAlarms: onOpenAlarms),
          footer: _Controls(
            moment: moment,
            headline: headline,
            controller: controller,
            alarmLabel: alarmLabel,
            onOpenAlarms: onOpenAlarms,
          ),
          fixed: _SafeStrip(moment: moment, controller: controller),
        );
      },
    );
  }
}

class _BoardBody extends StatelessWidget {
  const _BoardBody({required this.moment, required this.headline, required this.onOpenAlarms});

  final StationMoment moment;
  final Headline? headline;
  final VoidCallback onOpenAlarms;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final status = moment.status;
    final head = headline;
    if (status == null || head == null) {
      // Nothing has ever come from Aired: the band above says why.
      return Text(
        moment.level == Freshness.starting ? BoardWords.lineStarting : BoardWords.nothingKnown,
        style: look.body,
      );
    }
    final rules = moment.rules;
    final live = moment.level.isLive;
    final needs = live ? worstNeedingPerson(status.alarms) : null;
    final size = MediaQuery.sizeOf(context);
    final wide = size.width >= AiredPage.wideFrom;

    final onAir = _OnAir(moment: moment, headline: head, wide: wide);
    final next = _Next(moment: moment, status: status);
    final side = <Widget>[
      if (!rules.movingThingsRemoved)
        Panel(child: _countdown(status, wide ? size.height / 15 : null)),
      if (!rules.movingThingsRemoved && status.mainOutput != null)
        Panel(
          child: LevelMeter(
            name: status.mainOutput!.name,
            leftDb: status.mainOutput!.peakL,
            rightDb: status.mainOutput!.peakR,
            slow: rules.metersSaySlow,
            notLive: rules.greyed,
            clock: moment.session.clock,
          ),
        ),
    ];
    final gap = SizedBox(height: look.gap, width: look.gap);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        SummaryLine(summary: summaryOf(status, head), live: live),
        if (needs != null) ...[
          gap,
          Semantics(
            container: true,
            liveRegion: true,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Padding(
                  padding: const EdgeInsets.only(top: 3),
                  child: ShapeMark(AiredShape.triangle, colour: look.colours.text),
                ),
                SizedBox(width: look.gap),
                Expanded(child: Text(needs.todo!, style: look.state)),
              ],
            ),
          ),
        ],
        gap,
        AsOf(
          greyed: rules.greyed,
          time: rules.showAsOf ? moment.asOfWords : null,
          child: wide
              ? Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Expanded(
                      flex: 3,
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [onAir, gap, next],
                      ),
                    ),
                    if (side.isNotEmpty) ...[
                      gap,
                      Expanded(
                        flex: 2,
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            for (final (i, w) in side.indexed) ...[if (i > 0) gap, w],
                          ],
                        ),
                      ),
                    ],
                  ],
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    onAir,
                    for (final w in side) ...[gap, w],
                    gap,
                    next,
                  ],
                ),
        ),
        // The alarms, each in three sentences, exactly as Aired wrote them.
        for (final alarm in worstFirst(status.alarms)) ...[
          gap,
          AsOf(
            greyed: rules.greyed,
            child: AlarmCard(
              alarm: alarm,
              zone: moment.zone.offset,
              level: moment.level,
              now: live ? status.time : null,
              onDetails: onOpenAlarms,
            ),
          ),
        ],
      ],
    );
  }

  Widget _countdown(StationStatus status, double? figureSize) {
    final hard = status.nextHard;
    final rules = moment.rules;
    return Countdown(
      remaining: hard == null ? null : Duration(milliseconds: hard.inMs) - moment.movedOn,
      what: hard == null
          ? null
          : BoardWords.timedItemAt(Words.clockTime(hard.time.wallClock)),
      stoppedAsOf: rules.countdownsRun || hard == null ? null : moment.asOfWords,
      figureSize: figureSize,
    );
  }
}

/// ON AIR: the headline word, what it means, and (only when the log's item really is what
/// is heard) its progress.
class _OnAir extends StatelessWidget {
  const _OnAir({required this.moment, required this.headline, required this.wide});

  final StationMoment moment;
  final Headline headline;
  final bool wide;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final height = MediaQuery.sizeOf(context).height;
    // Readable at 2 m on a wide screen: the title one fifteenth of the height, the state
    // word half that (design 15).
    final titleSize = wide ? (height / 15).clamp(34.0, 96.0) : 30.0;
    final wordSize = wide ? (height / 30).clamp(22.0, 48.0) : 22.0;
    final item = headline.item;
    final artist = item == null ? null : itemArtist(item);
    final (AiredShape shape, Color mark) = switch (headline.kind) {
      HeadlineKind.onAir || HeadlineKind.onAirNothing || HeadlineKind.live => (
          AiredShape.dot,
          c.text,
        ),
      HeadlineKind.stopped => (AiredShape.square, c.text),
      HeadlineKind.starting => (AiredShape.ring, c.text),
      _ => (AiredShape.triangle, c.text),
    };
    return Panel(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Semantics(
            container: true,
            // Not announced on every song: the bands and the alarms announce what matters.
            label: [headline.word, headline.line].join(Words.pause),
            excludeSemantics: true,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    ShapeMark(shape, colour: mark),
                    SizedBox(width: look.gap * 0.75),
                    Expanded(
                      child: Text(
                        headline.word,
                        style: look.state.copyWith(fontSize: wordSize),
                      ),
                    ),
                  ],
                ),
                SizedBox(height: look.gap * 0.5),
                Text(
                  headline.line,
                  style: look.state.copyWith(fontSize: titleSize, height: 1.1),
                  maxLines: 3,
                  overflow: TextOverflow.ellipsis,
                ),
              ],
            ),
          ),
          if (artist != null || item != null)
            Wrap(
              spacing: look.pad,
              children: [
                if (artist != null) Text(artist, style: look.body),
                if (item != null) Text(item.kind, style: look.small),
              ],
            ),
          if (headline.logAt != null) Text(headline.logAt!, style: look.body),
          if (item != null && !moment.rules.movingThingsRemoved) ...[
            SizedBox(height: look.gap),
            ProgressBar(
              gone: Duration(milliseconds: item.progressMs) + moment.movedOn,
              length: item.ends.instant.difference(item.started.instant),
            ),
          ],
        ],
      ),
    );
  }
}

/// NEXT: three items in Simple mode, each with its planned start in the station's own time.
class _Next extends StatelessWidget {
  const _Next({required this.moment, required this.status});

  final StationMoment moment;
  final StationStatus status;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final items = status.next.take(3).toList();
    return Panel(
      heading: BoardWords.next,
      child: items.isEmpty
          ? Text(BoardWords.nothingNext, style: look.body)
          : Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                for (final item in items)
                  Padding(
                    padding: EdgeInsets.only(bottom: look.gap * 0.5),
                    child: MergeSemantics(
                      child: Wrap(
                        spacing: look.gap,
                        children: [
                          Text(
                            Words.clockTime(item.started.wallClock, seconds: true),
                            style: look.body.copyWith(
                              fontFeatures: const [FontFeature.tabularFigures()],
                            ),
                          ),
                          Text(
                            itemArtist(item) == null
                                ? itemTitle(item)
                                : BoardWords.titleAndArtist(itemTitle(item), itemArtist(item)!),
                            style: look.body.copyWith(fontWeight: FontWeight.w700),
                          ),
                          Text(item.kind, style: look.small),
                        ],
                      ),
                    ),
                  ),
              ],
            ),
    );
  }
}

/// The controls, fixed at the bottom: why some are off, the buttons, the question, and the
/// line that always says whether Aired answered.
class _Controls extends StatelessWidget {
  const _Controls({
    required this.moment,
    required this.headline,
    required this.controller,
    required this.alarmLabel,
    required this.onOpenAlarms,
  });

  final StationMoment moment;
  final Headline? headline;
  final BoardController controller;
  final String? alarmLabel;
  final VoidCallback onOpenAlarms;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final level = moment.level;
    final live = level.isLive;
    final status = moment.status;
    final onAirItem = live ? headline?.item : null;
    final asking = controller.question != null || controller.choosingPlayNow;
    final choices = live && status != null && onAirItem != null
        ? playNowChoices(status)
        : const <StatusItem>[];

    final skip = BigButton(
      label: BoardWords.skip,
      detail: onAirItem == null ? null : itemTitle(onAirItem),
      control: AiredControl.skip,
      level: level,
      waiting: controller.waiting(AiredControl.skip),
      onPressed: onAirItem != null && !asking && controller.armed(AiredControl.skip)
          ? controller.askSkip
          : null,
    );
    final playNow = BigButton(
      label: BoardWords.playNow,
      control: AiredControl.playNow,
      level: level,
      waiting: controller.waiting(AiredControl.playNow),
      onPressed: choices.isNotEmpty && !asking && controller.armed(AiredControl.playNow)
          ? controller.choosePlayNow
          : null,
    );
    final whatsWrong = BigButton.local(
      label: BoardWords.whatsWrong,
      // An old count is not the present: not live, it says when it was right; with
      // nothing from Aired yet, it says nothing is known.
      detail: moment.status == null
          ? BoardWords.alarmsNotKnown
          : moment.rules.showAsOf && moment.asOfWords != null
              ? BoardWords.countAsOf(
                  alarmLabel ?? BoardWords.noAlarms,
                  Words.asOf(moment.asOfWords!),
                )
              : alarmLabel ?? BoardWords.noAlarms,
      onPressed: onOpenAlarms,
    );
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        ControlsLine(controlState(AiredControl.skip, level)),
        if (controller.slowConnection)
          Padding(
            padding: EdgeInsets.only(bottom: look.gap * 0.5),
            child: Text(Words.slowConnection, style: look.small),
          ),
        if (controller.choosingPlayNow)
          _PlayNowList(controller: controller, level: level, choices: choices)
        else if (controller.question != null)
          _Question(controller: controller, question: controller.question!, level: level),
        SizedBox(height: look.gap * 0.5),
        Wrap(
          spacing: look.gap,
          runSpacing: look.gap,
          children: [skip, playNow, whatsWrong],
        ),
        _Result(controller: controller, level: level),
      ],
    );
  }
}

/// STOP and BACK TO LOG, in the strip that never scrolls away (design 9.1: "an emergency
/// stop must not be hidden"), at every window size and text size.
class _SafeStrip extends StatelessWidget {
  const _SafeStrip({required this.moment, required this.controller});

  final StationMoment moment;
  final BoardController controller;

  /// How many control heights the strip must have for the two to sit one above the other:
  /// STOP, BACK TO LOG with its added line, and a little for the sentence.
  static const double stackedNeeds = 4.5;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final level = moment.level;
    final live = level.isLive;
    final stopped = live && (moment.status?.stopped ?? false);
    // Stop is always on the board. Once the station is stopped there is nothing more for
    // it to do, so it reads as off; while the display is not live it stays on (the screen
    // cannot know), and Aired answers.
    final Widget stop = stopped
        ? BigButton(
            label: BoardWords.stop,
            detail: BoardWords.alreadyStopped,
            control: AiredControl.stop,
            level: level,
            kind: BigButtonKind.danger,
            onPressed: null,
          )
        : HoldToConfirmButton(
            label: BoardWords.stop,
            sentence: BoardWords.stopSentence,
            action: AiredControl.stop,
            control: AiredControl.stop,
            level: level,
            waiting: controller.waiting(AiredControl.stop),
            clock: moment.session.clock,
            // The button keeps its size and place; only the words under it give way.
            fitWords: true,
            onConfirmed: controller.stopConfirmed,
          );
    // Back to log is lit only when it would do something; while the display is not live
    // it stays on, because the screen cannot know.
    final backOn = !live || stopped;
    final back = BigButton(
      label: backOn ? BoardWords.backToLog : BoardWords.onTheLog,
      control: AiredControl.backToLog,
      level: level,
      kind: BigButtonKind.safe,
      waiting: controller.waiting(AiredControl.backToLog),
      onPressed: backOn && controller.armed(AiredControl.backToLog) ? controller.backToLog : null,
    );

    final scale = MediaQuery.textScalerOf(context).scale(1);
    return LayoutBuilder(
      builder: (context, box) {
        // Neither button is ever drawn smaller than the design's size for a control
        // (design 15), and nothing under STOP can move or resize it: the words under it
        // are what give way when the strip is short.
        // One above the other where the strip is narrow and has the height for two, so
        // each keeps the full width; otherwise side by side.
        final stacked =
            box.maxWidth < 440 * scale && box.maxHeight >= stackedNeeds * look.target * scale;
        if (stacked) {
          return Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [Flexible(child: stop), SizedBox(height: look.gap), back],
          );
        }
        return Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Flexible(
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 460),
                child: stop,
              ),
            ),
            SizedBox(width: look.gap),
            Flexible(child: back),
          ],
        );
      },
    );
  }
}

/// `Skip "Blue Sky Morning"?` **Skip it** / **No**. When it can no longer be answered Yes
/// it becomes a line saying nothing was sent (design 9.2).
class _Question extends StatelessWidget {
  const _Question({required this.controller, required this.question, required this.level});

  final BoardController controller;
  final BoardQuestion question;
  final Freshness level;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final closed = question.closedLine;
    return Semantics(
      container: true,
      liveRegion: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(closed ?? question.text, style: look.state),
          SizedBox(height: look.gap),
          Wrap(
            spacing: look.gap,
            runSpacing: look.gap,
            children: [
              // No comes first and has the focus: the safe answer is the easy one.
              BigButton.local(
                label: closed == null ? Words.no : BoardWords.close,
                autofocus: true,
                onPressed: controller.answerNo,
              ),
              if (closed == null)
                BigButton(
                  label: question.yes,
                  control: question.control,
                  level: level,
                  kind: BigButtonKind.main,
                  onPressed: controller.answerYes,
                ),
            ],
          ),
          SizedBox(height: look.gap),
        ],
      ),
    );
  }
}

/// The items left in this part of the log, for **Play now**.
class _PlayNowList extends StatelessWidget {
  const _PlayNowList({required this.controller, required this.level, required this.choices});

  final BoardController controller;
  final Freshness level;
  final List<StatusItem> choices;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    return Semantics(
      container: true,
      liveRegion: true,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            choices.isEmpty ? BoardWords.playNowNothing : BoardWords.playNowChoose,
            style: look.state,
          ),
          SizedBox(height: look.gap),
          Wrap(
            spacing: look.gap,
            runSpacing: look.gap,
            children: [
              BigButton.local(label: Words.no, autofocus: true, onPressed: controller.answerNo),
              for (final item in choices)
                BigButton(
                  label: itemTitle(item),
                  // Always with its planned time and what it is, so the choice can be
                  // told apart even when a title cannot be drawn.
                  detail: itemByTime(item, onAir: false),
                  control: AiredControl.playNow,
                  level: level,
                  onPressed: () => controller.pickPlayNow(item),
                ),
            ],
          ),
          SizedBox(height: look.gap),
        ],
      ),
    );
  }
}

/// The result line (design 8.1): Aired's own words, and what may follow.
class _Result extends StatelessWidget {
  const _Result({required this.controller, required this.level});

  final BoardController controller;
  final Freshness level;

  @override
  Widget build(BuildContext context) {
    final result = controller.result;
    if (result == null) return const SizedBox.shrink();
    final look = AiredTheme.of(context);
    final c = look.colours;
    final (AiredShape shape, Signal? signal) = switch (result.tone) {
      ResultTone.good => (AiredShape.tick, Signal.good),
      ResultTone.problem => (AiredShape.cross, null),
      ResultTone.unknown => (AiredShape.diamond, Signal.caution),
    };
    final tone = signal == null ? null : c.signal(signal);
    final again = controller.tryAgainNow;
    final last = result.last;
    return Padding(
      padding: EdgeInsets.only(top: look.gap),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Semantics(
            container: true,
            liveRegion: true,
            label: controller.resultText,
            excludeSemantics: true,
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: tone?.bg ?? c.surface,
                border: Border.all(color: tone?.edge ?? c.line, width: look.edge),
                borderRadius: BorderRadius.circular(look.radius),
              ),
              child: Padding(
                padding: EdgeInsets.symmetric(horizontal: look.pad, vertical: look.gap * 0.75),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Padding(
                      padding: const EdgeInsets.only(top: 3),
                      child: ShapeMark(shape, colour: tone?.fg ?? c.text),
                    ),
                    SizedBox(width: look.gap),
                    Expanded(
                      child: Text(
                        controller.resultText ?? result.message,
                        style: look.body.copyWith(
                          color: tone?.fg ?? c.text,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
          if (last != null && (again != TryAgain.nothing || controller.mayLookUp)) ...[
            SizedBox(height: look.gap),
            Wrap(
              spacing: look.gap,
              runSpacing: look.gap,
              children: [
                if (again != TryAgain.nothing)
                  // It may end in a command, so it is lit by the control's own rule.
                  BigButton(
                    label: Words.tryAgain,
                    control: last.press.request.control,
                    level: level,
                    onPressed: controller.tryAgain,
                  ),
                if (controller.mayLookUp)
                  BigButton.local(
                    label: BoardWords.checkWhatHappened,
                    onPressed: controller.lookUp,
                  ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}
