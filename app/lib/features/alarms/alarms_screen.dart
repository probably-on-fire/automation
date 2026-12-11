import 'dart:async';

import 'package:flutter/widgets.dart';

import '../../core/api/api_result.dart';
import '../../core/models/aired.dart';
import '../../core/models/alarm.dart';
import '../../core/time/clock.dart';
import '../../ui/parts/alarm_card.dart';
import '../../ui/parts/bands.dart';
import '../../ui/parts/big_button.dart';
import '../../ui/parts/controls_off.dart';
import '../../ui/theme/aired_theme.dart';
import '../../words/words.dart';
import '../aired/aired_rows.dart';
import '../board/board_view.dart';
import '../board/board_words.dart';
import '../board/screen_parts.dart';
import '../board/station_session.dart';

/// Alarms, in plain words (design 8.7): every active alarm as Aired's own three sentences,
/// then the history of raises and clears. When nothing is wrong it says so and shows the
/// last few things that aired (design 10).
///
/// The active alarms come from the live status the board already has (no second
/// connection). Nobody can dismiss an alarm: alarms clear themselves. **I've seen this**
/// and **Ask about this** need routes that are not built yet, so they are not shown.
class AlarmsScreen extends StatefulWidget {
  const AlarmsScreen({
    super.key,
    required this.session,
    required this.onBack,
    required this.onPairAgain,
  });

  final StationSession session;
  final VoidCallback onBack;
  final VoidCallback onPairAgain;

  /// How often the history and the last things aired are read again while on screen.
  static const Duration readEvery = Duration(seconds: 15);

  @override
  State<AlarmsScreen> createState() => _AlarmsScreenState();
}

class _AlarmsScreenState extends State<AlarmsScreen> {
  CancelScheduled? _poll;
  StreamSubscription<void>? _changes;
  List<AlarmHistoryEvent>? _history;
  bool _historyUnread = false;
  List<AiredItemRow> _lastAired = const [];
  final Set<String> _details = {};
  bool _reading = false;

  StationSession get _session => widget.session;

  @override
  void initState() {
    super.initState();
    unawaited(_read());
    _poll = _session.scheduler.every(AlarmsScreen.readEvery, () => unawaited(_read()));
    // The first read waits for the display to be live.
    _changes = _session.connection.changes.listen((_) {
      if (_history == null && !_historyUnread) unawaited(_read());
    });
  }

  @override
  void dispose() {
    _poll?.call();
    unawaited(_changes?.cancel());
    super.dispose();
  }

  /// Reading routes only; skipped while the display is not live (the live connection is
  /// already trying to get back, and the picture is shown greyed).
  Future<void> _read() async {
    if (_reading || !_session.connection.freshness.level.isLive) return;
    _reading = true;
    try {
      final history = await _session.client.alarmHistory(_session.station);
      final aired = await _session.client.aired(_session.station);
      if (!mounted) return;
      setState(() {
        if (history is ApiOk<List<AlarmHistoryEvent>>) {
          _history = history.value;
          _historyUnread = false;
        } else {
          _historyUnread = true;
        }
        if (aired is ApiOk<AiredDay>) {
          _lastAired = aired.value.rows.whereType<AiredItemRow>().toList().reversed.take(5).toList();
        }
      });
    } on Object {
      if (mounted) setState(() => _historyUnread = true);
    } finally {
      _reading = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    return SessionBuilder(
      session: _session,
      builder: (context, reading, status) {
        final moment = StationMoment(_session, reading, status);
        if (moment.rules.fullScreenSignedOut) {
          return SignedOutScreen(station: _session.stationName, onPairAgain: widget.onPairAgain);
        }
        final look = AiredTheme.of(context);
        final alarms = worstFirst(status?.alarms ?? const []);
        final live = moment.level.isLive;
        final gap = SizedBox(height: look.gap);
        return AiredPage(
          header: StationHeader(
            moment: moment,
            title: BoardWords.alarmsTitle,
            actions: [
              BigButton.local(label: BoardWords.back, onPressed: widget.onBack, autofocus: true),
            ],
          ),
          band: TopBand(bands: [moment.freshnessBand]),
          body: AsOf(
            greyed: moment.rules.greyed,
            time: moment.rules.showAsOf ? moment.asOfWords : null,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (alarms.isEmpty) ...[
                  Semantics(
                    liveRegion: true,
                    child: Text(
                      live ? BoardWords.alarmsNone : BoardWords.alarmsNoneNotLive,
                      style: look.state,
                    ),
                  ),
                  if (_lastAired.isNotEmpty) ...[
                    gap,
                    Panel(
                      heading: BoardWords.lastAired,
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          for (final row in _lastAired)
                            AiredItemLine(row: row, zone: moment.zone.offset),
                        ],
                      ),
                    ),
                  ],
                ],
                for (final alarm in alarms) ...[
                  AlarmCard(
                    alarm: alarm,
                    zone: moment.zone.offset,
                    level: moment.level,
                    now: live ? status?.time : null,
                    onDetails: () => setState(() {
                      if (!_details.remove(alarm.key)) _details.add(alarm.key);
                    }),
                  ),
                  if (_details.contains(alarm.key))
                    Padding(
                      padding: EdgeInsets.only(left: look.pad, top: look.gap * 0.5),
                      child: Semantics(
                        liveRegion: true,
                        child: Text(
                          [
                            BoardWords.detailsKey(alarm.key),
                            BoardWords.detailsRaised(
                              moment.clock(alarm.raised.instant, seconds: true),
                            ),
                            BoardWords.detailsCount(alarm.count),
                          ].join(Words.pause),
                          style: look.small,
                        ),
                      ),
                    ),
                  gap,
                ],
                gap,
                Panel(heading: BoardWords.history, child: _historyList(moment, look)),
              ],
            ),
          ),
        );
      },
    );
  }

  Widget _historyList(StationMoment moment, AiredLook look) {
    final history = _history;
    if (history == null) {
      return Text(_historyUnread ? BoardWords.historyUnread : BoardWords.reading, style: look.small);
    }
    if (history.isEmpty) return Text(BoardWords.historyNone, style: look.body);
    // Newest first; the last 30 are plenty for a glance.
    final lines = history.reversed.take(30).toList();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (_historyUnread) Text(BoardWords.historyUnread, style: look.small),
        for (final e in lines)
          Padding(
            padding: EdgeInsets.only(bottom: look.gap * 0.5),
            child: Text(
              BoardWords.historyLine(
                time: moment.clock(e.time.instant, seconds: true),
                event: switch (e.event) {
                  'raised' => BoardWords.eventRaised, // not shown
                  'cleared' => BoardWords.eventCleared, // not shown
                  final other => other,
                },
                level: switch (e.severityWord) {
                  null => '',
                  'critical' => Words.alarmUrgent, // not shown
                  'info' => Words.alarmInfo, // not shown
                  _ => Words.alarmWarning,
                },
                what: e.text ?? e.key,
              ),
              style: look.body,
            ),
          ),
      ],
    );
  }
}
