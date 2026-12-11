import 'package:flutter/widgets.dart';

import '../../core/live/screen_rules.dart';
import '../../core/models/alarm.dart';
import '../../core/time/station_time.dart';
import '../../words/words.dart';
import '../theme/aired_theme.dart';
import 'big_button.dart';
import 'shape_mark.dart';

/// One alarm as three sentences and nothing else: what happened, what Aired is doing, what
/// you should do (design 8.7; contract 11.1).
///
/// The sentences are Aired's own and are shown exactly as sent. When Aired sent no parts
/// (an older Aired, or an alarm this app has never heard of) its one sentence goes under
/// WHAT HAPPENED, WHAT AIRED IS DOING is left out, and WHAT YOU SHOULD DO says "Nothing
/// you need to do unless it stays. If it does, call (contact)."
///
/// The level is a word, a shape and a colour together: URGENT with a triangle, WARNING
/// with a diamond.
class AlarmCard extends StatelessWidget {
  const AlarmCard({
    super.key,
    required this.alarm,
    required this.zone,
    required this.seenControl,
    this.now,
    this.contact,
    this.onSeen,
    this.onAsk,
    this.onDetails,
    this.seenWaiting = false,
  });

  final Alarm alarm;

  /// The station's own offset from UTC, so times read as the station's clock does.
  final Duration zone;

  /// Aired's time now, for "(2 min)". Left out when not known or not live.
  final StationTime? now;

  /// Who to call, for an alarm without parts ("Pat, 555-0142"); null when none was given.
  final String? contact;

  /// The three buttons. A null one is not shown (this screen may not, or it is not built).
  final VoidCallback? onSeen;
  final VoidCallback? onAsk;
  final VoidCallback? onDetails;

  /// Whether the staleness state allows **I've seen this** now: it acts on the station, so
  /// it is off while the display is not live. Required; there is no default that leaves
  /// it lit.
  final ControlState seenControl;

  /// "I've seen this" has been sent and Aired has not answered yet.
  final bool seenWaiting;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final (String level, AiredShape shape, Tone tone) = switch (alarm.severity) {
      AlarmSeverity.critical => (Words.alarmUrgent, AiredShape.triangle, c.urgent),
      AlarmSeverity.warning => (Words.alarmWarning, AiredShape.diamond, c.caution),
      AlarmSeverity.info => (Words.alarmInfo, AiredShape.dot, c.note),
    };
    final raised = Words.clockTime(alarm.raised.wallClockAt(zone));
    final t = now;
    final since = t == null
        ? Words.alarmSince(raised)
        : Words.alarmSinceFor(raised, t.instant.difference(alarm.raised.instant));
    final seen = alarm.seen;
    final String happened = alarm.happened ?? alarm.text;
    final String? doing = alarm.hasParts ? alarm.doing : null;
    final String? todo = alarm.hasParts ? alarm.todo : Words.alarmNoPartsTodo(contact);

    return Semantics(
      container: true,
      explicitChildNodes: true,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: c.surface,
          border: Border.all(color: c.line, width: look.edge),
          borderRadius: BorderRadius.circular(look.radius),
        ),
        child: ClipRRect(
          borderRadius: BorderRadius.circular(look.radius - look.edge),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Semantics(
                header: true,
                label: [level, since].join(Words.pause),
                excludeSemantics: true,
                child: ColoredBox(
                  color: tone.bg,
                  child: Padding(
                    padding: EdgeInsets.symmetric(
                      horizontal: look.pad,
                      vertical: look.gap * 0.75,
                    ),
                    child: Wrap(
                      spacing: look.gap,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: [
                        Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            ShapeMark(shape, colour: tone.fg),
                            SizedBox(width: look.gap * 0.75),
                            Flexible(
                              child: Text(level, style: look.state.copyWith(color: tone.fg)),
                            ),
                          ],
                        ),
                        Text(since, style: look.small.copyWith(color: tone.fg)),
                      ],
                    ),
                  ),
                ),
              ),
              Padding(
                padding: EdgeInsets.all(look.pad),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    _Part(heading: Words.alarmHappened, sentence: happened),
                    if (doing != null) _Part(heading: Words.alarmDoing, sentence: doing),
                    if (todo != null) _Part(heading: Words.alarmTodo, sentence: todo),
                    if (alarm.count > 1)
                      Text(Words.alarmCount(alarm.count), style: look.small),
                    if (seen != null)
                      Text(
                        Words.alarmSeenBy(seen.by, Words.clockTime(seen.at.wallClockAt(zone))),
                        style: look.small,
                      ),
                    if (onSeen != null || onAsk != null || onDetails != null) ...[
                      SizedBox(height: look.gap),
                      Wrap(
                        spacing: look.gap,
                        runSpacing: look.gap,
                        children: [
                          if (onSeen != null && seen == null)
                            BigButton(
                              label: Words.alarmSeenButton,
                              control: seenControl,
                              waiting: seenWaiting,
                              onPressed: onSeen,
                            ),
                          if (onAsk != null)
                            BigButton(
                              label: Words.alarmAskButton,
                              control: alwaysOn,
                              onPressed: onAsk,
                            ),
                          if (onDetails != null)
                            BigButton(
                              label: Words.alarmDetailsButton,
                              control: alwaysOn,
                              onPressed: onDetails,
                            ),
                        ],
                      ),
                    ],
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _Part extends StatelessWidget {
  const _Part({required this.heading, required this.sentence});
  final String heading;
  final String sentence;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    return Padding(
      padding: EdgeInsets.only(bottom: look.gap),
      child: MergeSemantics(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(heading, style: look.heading),
            Text(sentence, style: look.body),
          ],
        ),
      ),
    );
  }
}
