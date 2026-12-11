import 'dart:async';

import 'package:flutter/widgets.dart';

import '../../core/api/api_result.dart';
import '../../core/models/aired.dart';
import '../../core/time/clock.dart';
import '../../ui/parts/bands.dart';
import '../../ui/parts/big_button.dart';
import '../../ui/parts/controls_off.dart';
import '../../ui/parts/shape_mark.dart';
import '../../ui/theme/aired_theme.dart';
import '../../words/words.dart';
import '../board/board_view.dart';
import '../board/board_words.dart';
import '../board/screen_parts.dart';
import '../board/station_session.dart';
import 'aired_rows.dart';

/// What aired (design 8.6; contract 14): the station's own record for its current log
/// date, newest first, each row ending in words. A gap in the record is shown as a gap,
/// never hidden. **Only problems** leaves the rows that did not air, and the gaps.
///
/// Read when the screen opens and every 15 seconds while it is on screen (contract 8.6),
/// never faster. Other days, "Go to time", search and the audit's "who did what" come
/// with the full screen (track A3's later work); this is what the first slice shows.
class AiredScreen extends StatefulWidget {
  const AiredScreen({
    super.key,
    required this.session,
    required this.onBack,
    required this.onPairAgain,
  });

  final StationSession session;
  final VoidCallback onBack;
  final VoidCallback onPairAgain;

  static const Duration readEvery = Duration(seconds: 15);

  @override
  State<AiredScreen> createState() => _AiredScreenState();
}

class _AiredScreenState extends State<AiredScreen> {
  CancelScheduled? _poll;
  StreamSubscription<void>? _changes;
  AiredDay? _day;
  String? _problem;
  bool _onlyProblems = false;
  bool _reading = false;
  bool _asked = false;

  /// The rows as shown (newest first, filtered): worked out once per read or toggle, not
  /// on every redraw.
  List<AiredRow> _rows = const [];

  StationSession get _session => widget.session;

  @override
  void initState() {
    super.initState();
    unawaited(_read());
    _poll = _session.scheduler.every(AiredScreen.readEvery, () => unawaited(_read()));
    // The first read waits for the display to be live.
    _changes = _session.connection.changes.listen((_) {
      if (!_asked) unawaited(_read());
    });
  }

  @override
  void dispose() {
    _poll?.call();
    unawaited(_changes?.cancel());
    super.dispose();
  }

  void _show() {
    final all = _day?.rows.reversed ?? const <AiredRow>[];
    _rows = (_onlyProblems ? all.where(isProblem) : all).toList();
  }

  Future<void> _read() async {
    if (_reading || !_session.connection.freshness.level.isLive) return;
    _reading = true;
    _asked = true;
    try {
      final answer = await _session.client.aired(_session.station);
      if (!mounted) return;
      setState(() {
        switch (answer) {
          case ApiOk(:final value):
            _day = value;
            _problem = null;
          case ApiRefused(status: 404):
            // No record yet for this log date: said plainly, not as a fault.
            _day = null;
            _problem = BoardWords.airedNoRecord;
          default:
            _problem = BoardWords.airedUnread;
        }
        _show();
      });
    } on Object {
      if (mounted) setState(() => _problem = BoardWords.airedUnread);
    } finally {
      _reading = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    // The list is rebuilt only when what it depends on changes (greyed, the "as of" time,
    // the station's zone), not four times a second; the header and the band keep time by
    // themselves. The list itself is lazy: only the rows on screen are built.
    return SessionBuilder(
      session: _session,
      only: (reading, status) {
        final m = StationMoment(_session, reading, status);
        return (
          m.rules.fullScreenSignedOut,
          m.rules.greyed,
          m.rules.showAsOf ? m.asOfWords : null,
          m.zone,
        );
      },
      builder: (context, reading, status) {
        final moment = StationMoment(_session, reading, status);
        if (moment.rules.fullScreenSignedOut) {
          return SignedOutScreen(station: _session.stationName, onPairAgain: widget.onPairAgain);
        }
        final look = AiredTheme.of(context);
        final day = _day;
        final problem = _problem;
        final rows = _rows;
        final greyed = moment.rules.greyed;
        final lead = <Widget>[
          if (greyed && moment.rules.showAsOf && moment.asOfWords != null)
            AsOf(greyed: true, time: moment.asOfWords, child: const SizedBox.shrink()),
          if (day != null) Text(BoardWords.airedFor(day.date), style: look.small),
          if (problem != null)
            Semantics(liveRegion: true, child: Text(problem, style: look.body)),
          if (day == null && problem == null) Text(BoardWords.reading, style: look.small),
          if (day != null && rows.isEmpty)
            Text(
              _onlyProblems ? BoardWords.airedNoProblems : BoardWords.airedNone,
              style: look.body,
            ),
          SizedBox(height: look.gap),
        ];
        return AiredPage(
          header: SessionBuilder(
            session: _session,
            builder: (context, reading, status) => StationHeader(
              moment: StationMoment(_session, reading, status),
              title: BoardWords.airedTitle,
              actions: [
                BigButton.local(label: BoardWords.back, onPressed: widget.onBack, autofocus: true),
                BigButton.local(
                  label: _onlyProblems ? BoardWords.airedEverything : BoardWords.airedOnlyProblems,
                  onPressed: () => setState(() {
                    _onlyProblems = !_onlyProblems;
                    _show();
                  }),
                ),
              ],
            ),
          ),
          band: SessionBuilder(
            session: _session,
            builder: (context, reading, status) =>
                TopBand(bands: [StationMoment(_session, reading, status).freshnessBand]),
          ),
          itemCount: lead.length + rows.length,
          itemBuilder: (context, i) => i < lead.length
              ? lead[i]
              : AsOf(greyed: greyed, child: _row(rows[i - lead.length], moment, look)),
        );
      },
    );
  }

  Widget _row(AiredRow row, StationMoment moment, AiredLook look) => switch (row) {
        AiredItemRow() => AiredItemLine(row: row, zone: moment.zone.offset),
        AiredGap(:final reason, :final clockMovedBack) => Padding(
            padding: EdgeInsets.only(bottom: look.gap * 0.75),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Padding(
                  padding: const EdgeInsets.only(top: 3),
                  child: ShapeMark(AiredShape.ring, colour: look.colours.text, size: 14),
                ),
                SizedBox(width: look.gap * 0.5),
                Expanded(
                  child: Text(
                    clockMovedBack ? BoardWords.gapClockBack(reason) : BoardWords.gapRow(reason),
                    style: look.body,
                  ),
                ),
              ],
            ),
          ),
        AiredLiveRow(:final title, :final source, :final start, :final ended) => Padding(
            padding: EdgeInsets.only(bottom: look.gap * 0.75),
            child: Text(
              [
                stationClock(start.instant, moment.zone.offset, seconds: true),
                BoardWords.liveRow(title ?? source, ended),
              ].join(Words.space),
              style: look.body,
            ),
          ),
      };
}
