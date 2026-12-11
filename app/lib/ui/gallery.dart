// The parts gallery: every part of lib/ui in every state, for a reviewer or the owner to
// look at. It is not a screen of the product and never ships in a release build:
// [GalleryDoor] shows its link in debug builds only.
//
// To look at it by itself in a browser:
//
//     flutter run -d web-server -t lib/ui/gallery.dart
//
// The sentences here are made-up sample data and labels for reviewers, not the product's
// words, so this file (alone) is left out of the word-list scan in test/words/words_test.dart.

import 'package:flutter/foundation.dart' show kDebugMode;
import 'package:flutter/widgets.dart';

import '../core/live/freshness.dart';
import '../core/live/screen_rules.dart';
import '../core/models/alarm.dart';
import '../core/models/status.dart';
import '../core/time/clock.dart';
import '../core/time/station_time.dart';
import '../words/words.dart';
import 'parts/alarm_card.dart';
import 'parts/bands.dart';
import 'parts/big_button.dart';
import 'parts/controls_off.dart';
import 'parts/countdown.dart';
import 'parts/hold_to_confirm.dart';
import 'parts/level_meter.dart';
import 'parts/shape_mark.dart';
import 'parts/summary_line.dart';
import 'theme/aired_theme.dart';

void main() {
  runApp(
    WidgetsApp(
      title: 'Aired parts gallery',
      color: const Color(0xFF12171E),
      debugShowCheckedModeBanner: false,
      builder: (context, _) => const AiredGallery(),
    ),
  );
}

/// In a debug build: [child] with a link to the gallery under it. In a release build: just
/// [child], and the gallery is not in the program at all.
class GalleryDoor extends StatefulWidget {
  const GalleryDoor({super.key, required this.child});
  final Widget child;

  @override
  State<GalleryDoor> createState() => _GalleryDoorState();
}

class _GalleryDoorState extends State<GalleryDoor> {
  bool _open = false;

  @override
  Widget build(BuildContext context) {
    if (!kDebugMode) return widget.child;
    if (_open) {
      return AiredGallery(onClose: () => setState(() => _open = false));
    }
    return Stack(
      children: [
        Positioned.fill(child: widget.child),
        Positioned(
          right: 16,
          bottom: 16,
          child: AiredTheme(
            look: AiredLook.of(AiredLookKind.dark),
            child: BigButton.local(
              label: 'Parts gallery (debug builds only)',
              onPressed: () => setState(() => _open = true),
            ),
          ),
        ),
      ],
    );
  }
}

// ---- Sample data (the same sentences as aired/api-examples) ----

final StationTime sampleNow = StationTime.tryParse('2026-12-11T20:14:07Z')!;
const Duration sampleZone = Duration(hours: -5);

final Alarm sampleUrgent = Alarm(
  key: 'silence',
  severityWord: 'critical',
  text:
      'The programme was silent for 20 seconds. Aired switched to the fallback audio and '
      'will switch back as soon as the programme has sound again. Check the item that was '
      'on air ("Blue Sky Morning"): its file may be silent.',
  raised: StationTime.tryParse('2026-12-11T20:12:02.5Z')!,
  count: 1,
  happened: 'The programme was silent for 20 seconds.',
  doing:
      'Aired switched to the fallback audio and will switch back as soon as the '
      'programme has sound again.',
  todo: 'Check the item that was on air ("Blue Sky Morning"): its file may be silent.',
  needsPersonField: true,
);

final Alarm sampleWarningSeen = Alarm(
  key: 'file-missing:p0415',
  severityWord: 'warning',
  text: 'The log asked for "Acme Tyres 30s", but that file is not in the audio folder.',
  raised: StationTime.tryParse('2026-12-11T18:40:00Z')!,
  count: 3,
  happened: 'The log asked for "Acme Tyres 30s", but that file is not in the audio folder.',
  doing: 'Aired played another item in its place and recorded this one as not aired.',
  todo: r'Add the file to the audio folder (D:\Music) before it is next due.',
  needsPersonField: true,
  seen: AlarmSeen(
    by: 'Sam (Studio tablet)',
    at: StationTime.tryParse('2026-12-11T20:13:40Z')!,
  ),
);

final Alarm sampleNoParts = Alarm(
  key: 'something-new',
  severityWord: 'warning',
  text: 'Something this app has never heard of happened on the station PC.',
  raised: StationTime.tryParse('2026-12-11T20:13:30Z')!,
  count: 1,
);

final Alarm sampleInfo = Alarm(
  key: 'pairing-waiting',
  severityWord: 'info',
  text: 'A phone is waiting to be allowed.',
  raised: StationTime.tryParse('2026-12-11T20:10:00Z')!,
  count: 1,
  happened: 'A phone called "Sam\'s phone" is asking to be a remote.',
  doing: 'Aired is keeping it waiting and it cannot go on air.',
  todo: 'You do not need to do anything. If you know this phone, allow it.',
  needsPersonField: false,
);

/// One part of the gallery: a part in all its states.
class GallerySection {
  const GallerySection(this.id, this.title, this.build);

  /// A short name with no spaces (the golden pictures are named by it).
  final String id;
  final String title;
  final Widget Function(BuildContext context, GalleryActions actions) build;
}

/// What the gallery's buttons do: they only write a line saying what was pressed.
class GalleryActions {
  const GalleryActions({required this.say, this.clock});
  final void Function(String what) say;

  /// A fake clock for the hold-to-confirm controls in tests; the real one when null.
  final MonotonicClock? clock;
}

/// A title of 120 characters.
const String longTitle =
    'Symphony No. 9 in D minor, Op. 125 "Choral": IV. Presto, Allegro assai, Ode to Joy, '
    'live at the Harbour Hall, 2019 remaster';

const String stopSentence =
    'Stop the station? It will be SILENT until someone presses Back to log.';

Widget _gap(BuildContext context) =>
    SizedBox(height: AiredTheme.of(context).gap);

Widget _note(BuildContext context, String text) => Padding(
  padding: const EdgeInsets.only(top: 12, bottom: 4),
  child: Text(text, style: AiredTheme.of(context).small),
);

Widget _buttons(BuildContext context, List<Widget> children) {
  final look = AiredTheme.of(context);
  return Wrap(spacing: look.gap, runSpacing: look.gap, children: children);
}

/// Every part, in every state.
final List<GallerySection> gallerySections = [
  GallerySection('big_button', 'Big button', (context, a) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _note(context, 'On: plain, main, makes silence, safe direction'),
        _buttons(context, [
          BigButton(
            control: AiredControl.skip,
            level: Freshness.live,
            label: 'SKIP THIS',
            detail: 'Blue Sky Morning',
            onPressed: () => a.say('Skip this'),
          ),
          BigButton(
            control: AiredControl.playNow,
            level: Freshness.live,
            label: 'START NEXT',
            detail: 'Station ID',
            kind: BigButtonKind.main,
            onPressed: () => a.say('Start next'),
          ),
          BigButton(
            control: AiredControl.stop,
            level: Freshness.live,
            label: 'STOP CARTS',
            kind: BigButtonKind.danger,
            onPressed: () => a.say('Stop carts'),
          ),
          BigButton(
            control: AiredControl.backToLog,
            level: Freshness.live,
            label: 'BACK TO LOG',
            kind: BigButtonKind.safe,
            onPressed: () => a.say('Back to log'),
          ),
        ]),
        _note(
          context,
          'A very long title: two lines at most, so STOP stays where it is',
        ),
        _buttons(context, [
          BigButton(
            control: AiredControl.skip,
            level: Freshness.live,
            label: 'SKIP THIS',
            detail: longTitle,
            onPressed: () => a.say('Skip this (long title)'),
          ),
          BigButton(
            control: AiredControl.skip,
            level: Freshness.live,
            label: 'STOP CARTS',
            kind: BigButtonKind.danger,
            onPressed: () => a.say('Stop carts'),
          ),
        ]),
        _note(context, 'Sent, waiting for Aired to answer'),
        _buttons(context, [
          BigButton(
            control: AiredControl.skip,
            level: Freshness.live,
            label: 'SKIP THIS',
            waiting: true,
            onPressed: () => a.say('never'),
          ),
        ]),
        _note(context, 'Controls switched off: the display is not live'),
        _buttons(context, [
          BigButton(
            label: 'SKIP THIS',
            control: AiredControl.skip,
            level: Freshness.notLive,
            onPressed: () => a.say('never'),
          ),
          BigButton(
            label: 'PLAY NOW…',
            control: AiredControl.skip,
            level: Freshness.notLive,
            onPressed: () => a.say('never'),
          ),
        ]),
        _gap(context),
        ControlsLine(controlState(AiredControl.skip, Freshness.notLive)),
        _note(context, 'A safe control stays on while not live, and says so'),
        _buttons(context, [
          BigButton(
            label: 'BACK TO LOG',
            kind: BigButtonKind.safe,
            control: AiredControl.backToLog,
            level: Freshness.notLive,
            onPressed: () => a.say('Back to log'),
          ),
        ]),
        _note(context, 'Pressing would do nothing'),
        _buttons(context, [
          const BigButton(
            control: AiredControl.backToLog,
            level: Freshness.live,
            label: 'On the log',
            onPressed: null,
          ),
        ]),
      ],
    );
  }),
  GallerySection('hold_to_confirm', 'Hold to confirm', (context, a) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _note(context, 'Ready. A tap does nothing; hold for one second.'),
        HoldToConfirmButton(
          label: 'STOP',
          sentence: stopSentence,
          action: AiredControl.stop,
          control: AiredControl.stop,
          level: Freshness.live,
          clock: a.clock,
          onConfirmed: () => a.say('Stop (held for the full second)'),
        ),
        _note(context, 'Still on while the display is not live, and says so'),
        HoldToConfirmButton(
          label: 'STOP',
          sentence: stopSentence,
          action: AiredControl.stop,
          control: AiredControl.stop,
          level: Freshness.notLive,
          clock: a.clock,
          onConfirmed: () => a.say('Stop (not live)'),
        ),
        _note(context, 'Sent, waiting for Aired to answer'),
        HoldToConfirmButton(
          label: 'STOP',
          sentence: stopSentence,
          action: AiredControl.stop,
          control: AiredControl.stop,
          level: Freshness.live,
          waiting: true,
          clock: a.clock,
          onConfirmed: () => a.say('never'),
        ),
        _note(context, 'Switched off: the display is not live'),
        HoldToConfirmButton(
          label: 'HOLD TO GO LIVE',
          sentence: 'You will be on air on WXYZ-FM after this song.',
          kind: BigButtonKind.main,
          action: AiredControl.liveOn,
          control: AiredControl.liveOn,
          level: Freshness.notLive,
          clock: a.clock,
          onConfirmed: () => a.say('never'),
        ),
      ],
    );
  }),
  GallerySection('level_meter', 'Level meter', (context, a) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const LevelMeter(name: 'main', leftDb: -12, rightDb: -11),
        _gap(context),
        const LevelMeter(name: 'main', leftDb: -31, rightDb: -29.6),
        _gap(context),
        const LevelMeter(name: 'main', leftDb: -3, rightDb: -1.2),
        _gap(context),
        const LevelMeter(name: 'main', leftDb: -120, rightDb: -120),
        _gap(context),
        const LevelMeter(name: 'main', leftDb: null, rightDb: null),
        _gap(context),
        const LevelMeter(name: 'main', leftDb: -14, rightDb: -13, slow: true),
        _gap(context),
        const LevelMeter(
          name: 'main',
          leftDb: -14,
          rightDb: -13,
          notLive: true,
        ),
        _gap(context),
        const LevelMeter(
          name: 'your microphone',
          leftDb: -10,
          rightDb: -10,
          okWord: Words.levelGood,
        ),
      ],
    );
  }),
  GallerySection('countdown', 'Countdown', (context, a) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Countdown(
          remaining: Duration(minutes: 45, seconds: 53),
          what: 'News at 4:00 pm',
        ),
        _gap(context),
        const Countdown(
          remaining: Duration(hours: 1, minutes: 2, seconds: 3),
          what: 'News at 5:00 pm',
        ),
        _note(context, 'Not live: stopped, with the time it was last right'),
        const Countdown(
          remaining: Duration(minutes: 46, seconds: 8),
          what: 'News at 4:00 pm',
          stoppedAsOf: '3:13:52 pm',
        ),
        _note(context, 'At or past its time'),
        const Countdown(
          remaining: Duration(seconds: -4),
          what: 'News at 4:00 pm',
        ),
        _note(context, 'A very long name: two lines at most'),
        const Countdown(
          remaining: Duration(minutes: 3, seconds: 28),
          what: longTitle,
        ),
        _note(context, 'No timed item coming'),
        const Countdown(remaining: null),
      ],
    );
  }),
  GallerySection('alarm_card', 'Alarm card', (context, a) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        AlarmCard(
          alarm: sampleUrgent,
          zone: sampleZone,
          level: Freshness.live,
          now: sampleNow,
          onSeen: () => a.say("I've seen this"),
          onAsk: () => a.say('Ask about this'),
          onDetails: () => a.say('Details'),
        ),
        _gap(context),
        AlarmCard(
          alarm: sampleWarningSeen,
          zone: sampleZone,
          level: Freshness.live,
          now: sampleNow,
          onSeen: () => a.say('never: already seen'),
          onDetails: () => a.say('Details'),
        ),
        _note(
          context,
          'An alarm with no parts (an older Aired, or one this app does not know)',
        ),
        AlarmCard(
          alarm: sampleNoParts,
          zone: sampleZone,
          level: Freshness.live,
          now: sampleNow,
        ),
        _gap(context),
        AlarmCard(
          alarm: sampleInfo,
          zone: sampleZone,
          level: Freshness.live,
          contact: 'Pat, 555-0142',
        ),
      ],
    );
  }),
  GallerySection('bands', 'Bands (only one shows; the highest wins)', (
    context,
    a,
  ) {
    const notLive = FreshnessReading(level: Freshness.notLive);
    const longGone = FreshnessReading(
      level: Freshness.longGone,
      reason: NotLiveReason.cannotReach,
    );
    const starting = FreshnessReading(level: Freshness.starting);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Band(BandSpec.stopped()),
        _gap(context),
        Band(
          BandSpec.urgentAlarm(
            sampleUrgent,
            onOpen: () => a.say('Open the alarms'),
          ),
        ),
        _gap(context),
        Band(
          BandSpec.forFreshness(
            notLive,
            asOf: '3:13:52 pm',
            address: '192.168.1.5',
          )!,
        ),
        _gap(context),
        Band(
          BandSpec.forFreshness(
            longGone,
            asOf: '3:13:52 pm',
            address: '192.168.1.5',
            onTryNow: () => a.say('Try now'),
          )!,
        ),
        _gap(context),
        Band(BandSpec.forFreshness(starting, address: '192.168.1.5')!),
        _gap(context),
        const Band(BandSpec.liveAssist()),
        _gap(context),
        Band(BandSpec.remoteOnAir('Sam (phone)')),
      ],
    );
  }),
  GallerySection(
    'summary_and_stale',
    'Summary line, and things to look at while not live',
    (context, a) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const SummaryLine(
            summary: Summary(
              colour: 'green',
              text: 'ON AIR — everything is normal',
            ),
          ),
          _gap(context),
          const SummaryLine(
            summary: Summary(
              colour: 'amber',
              text: 'ON AIR — 2 things need attention',
            ),
          ),
          _gap(context),
          const SummaryLine(
            summary: Summary(
              colour: 'red',
              text: 'OFF AIR — Fallback audio is on air',
            ),
          ),
          _gap(context),
          const SummaryLine(
            summary: Summary(
              colour: 'green',
              text: 'ON AIR — everything is normal',
            ),
            live: false,
          ),
          _note(context, 'Greyed and headed "as of" while not live'),
          const AsOf(
            greyed: true,
            time: '3:13:52 pm',
            child: LevelMeter(name: 'main', leftDb: -12, rightDb: -11),
          ),
          _gap(context),
          ControlsLine(controlState(AiredControl.stop, Freshness.notLive)),
          _gap(context),
          ControlsLine(controlState(AiredControl.skip, Freshness.live)),
        ],
      );
    },
  ),
];

/// The gallery page: the looks, greyscale and double text size at the top, then every part.
class AiredGallery extends StatefulWidget {
  const AiredGallery({super.key, this.onClose});
  final VoidCallback? onClose;

  @override
  State<AiredGallery> createState() => _AiredGalleryState();
}

class _AiredGalleryState extends State<AiredGallery> {
  AiredLookKind _kind = AiredLookKind.dark;
  bool _grey = false;
  bool _double = false;
  bool _phone = false;
  String _last = 'Nothing pressed yet.';

  @override
  Widget build(BuildContext context) {
    final look = AiredLook.of(_kind, phone: _phone);
    final actions = GalleryActions(
      say: (what) => setState(() => _last = 'Pressed: $what'),
    );
    Widget page = AiredTheme(
      look: look,
      child: ColoredBox(
        color: look.colours.page,
        child: SafeArea(
          child: SingleChildScrollView(
            padding: EdgeInsets.all(look.pad),
            child: Center(
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 720),
                child: Builder(
                  builder: (context) => Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Text('Aired parts gallery', style: look.state),
                      _gap(context),
                      _buttons(context, [
                        if (widget.onClose != null)
                          BigButton.local(
                            label: 'Back',
                            onPressed: widget.onClose,
                          ),
                        for (final k in AiredLookKind.values)
                          BigButton.local(
                            label: k.name,
                            shape: k == _kind ? AiredShape.tick : null,
                            onPressed: () => setState(() => _kind = k),
                          ),
                        BigButton.local(
                          label: 'greyscale',
                          shape: _grey ? AiredShape.tick : null,
                          onPressed: () => setState(() => _grey = !_grey),
                        ),
                        BigButton.local(
                          label: 'double text size',
                          shape: _double ? AiredShape.tick : null,
                          onPressed: () => setState(() => _double = !_double),
                        ),
                        BigButton.local(
                          label: 'phone sizes',
                          shape: _phone ? AiredShape.tick : null,
                          onPressed: () => setState(() => _phone = !_phone),
                        ),
                      ]),
                      _gap(context),
                      Semantics(liveRegion: true, child: Text(_last)),
                      for (final s in gallerySections) ...[
                        SizedBox(height: look.pad * 2),
                        Text(s.title, style: look.state),
                        _gap(context),
                        s.build(context, actions),
                      ],
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
    if (_double) {
      page = MediaQuery(
        data: MediaQuery.of(context)
            .copyWith(textScaler: const TextScaler.linear(2)),
        child: page,
      );
    }
    return _grey ? Greyscale(child: page) : page;
  }
}
