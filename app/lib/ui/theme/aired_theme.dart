import 'package:flutter/widgets.dart';

/// The three looks (design 8.10, 15): dark for a studio (the default), light, and daylight
/// (very high contrast, light) for a phone outdoors.
enum AiredLookKind { dark, light, daylight }

/// A background with the text colour and edge that go on it. Every pair is checked for
/// contrast in `test/ui/theme_test.dart` (design 15: main text 7 to 1, the rest 4.5 to 1).
class Tone {
  const Tone(this.bg, this.fg, this.edge);
  final Color bg;
  final Color fg;
  final Color edge;
}

/// What a band, a card edge or a state mark is saying. Each has a word and a shape as well
/// as a colour wherever it is used (design 15: colour is never the only signal).
enum Signal { urgent, caution, note, good }

/// The colours of one look.
class AiredColours {
  const AiredColours({
    required this.page,
    required this.surface,
    required this.text,
    required this.muted,
    required this.line,
    required this.focus,
    required this.focusInner,
    required this.urgent,
    required this.caution,
    required this.note,
    required this.good,
    required this.plain,
    required this.main,
    required this.danger,
    required this.safe,
    required this.off,
    required this.meterTrack,
    required this.meterFill,
  });

  /// The page behind everything, and the cards and panels on it.
  final Color page;
  final Color surface;

  /// Main text and less important text, both on [page] and on [surface].
  final Color text;
  final Color muted;
  final Color line;

  /// The keyboard focus mark: two rings, one inside the other, in two colours far apart, so
  /// one of them shows against any button, band or card it is drawn on.
  final Color focus;
  final Color focusInner;

  final Tone urgent;
  final Tone caution;
  final Tone note;
  final Tone good;

  /// Buttons: an ordinary one, the main one of a screen, one that makes silence, one that
  /// goes the safe way, and any of them while it is switched off.
  final Tone plain;
  final Tone main;
  final Tone danger;
  final Tone safe;
  final Tone off;

  final Color meterTrack;
  final Color meterFill;

  Tone signal(Signal s) => switch (s) {
        Signal.urgent => urgent,
        Signal.caution => caution,
        Signal.note => note,
        Signal.good => good,
      };

  static const AiredColours dark = AiredColours(
    page: Color(0xFF12171E),
    surface: Color(0xFF1B2430),
    text: Color(0xFFF2F4F7),
    muted: Color(0xFFB8C0CC),
    line: Color(0xFF8B96A5),
    focus: Color(0xFFFFE066),
    focusInner: Color(0xFF000000),
    urgent: Tone(Color(0xFF8E1B16), Color(0xFFFFFFFF), Color(0xFFFF8A80)),
    caution: Tone(Color(0xFFE0A100), Color(0xFF000000), Color(0xFFFFD766)),
    note: Tone(Color(0xFF1D4E9E), Color(0xFFFFFFFF), Color(0xFF9CC2FF)),
    good: Tone(Color(0xFF14532D), Color(0xFFFFFFFF), Color(0xFF86E0A6)),
    plain: Tone(Color(0xFF2A3644), Color(0xFFF2F4F7), Color(0xFF8B96A5)),
    main: Tone(Color(0xFF1D4E9E), Color(0xFFFFFFFF), Color(0xFF9CC2FF)),
    danger: Tone(Color(0xFF8E1B16), Color(0xFFFFFFFF), Color(0xFFFF8A80)),
    safe: Tone(Color(0xFF14532D), Color(0xFFFFFFFF), Color(0xFF86E0A6)),
    off: Tone(Color(0xFF222932), Color(0xFFAEB6C1), Color(0xFF8B96A5)),
    meterTrack: Color(0xFF0A0D11),
    meterFill: Color(0xFFDDE3EA),
  );

  static const AiredColours light = AiredColours(
    page: Color(0xFFF1F3F6),
    surface: Color(0xFFFFFFFF),
    text: Color(0xFF111820),
    muted: Color(0xFF3D4753),
    line: Color(0xFF5B6572),
    focus: Color(0xFF0B3D91),
    focusInner: Color(0xFFFFFFFF),
    urgent: Tone(Color(0xFF8E1B16), Color(0xFFFFFFFF), Color(0xFF5C0F0B)),
    caution: Tone(Color(0xFFFFC533), Color(0xFF000000), Color(0xFF5C4300)),
    note: Tone(Color(0xFF1D4E9E), Color(0xFFFFFFFF), Color(0xFF0E2E63)),
    good: Tone(Color(0xFF14532D), Color(0xFFFFFFFF), Color(0xFF0A3019)),
    plain: Tone(Color(0xFFFFFFFF), Color(0xFF111820), Color(0xFF5B6572)),
    main: Tone(Color(0xFF1D4E9E), Color(0xFFFFFFFF), Color(0xFF0E2E63)),
    danger: Tone(Color(0xFF8E1B16), Color(0xFFFFFFFF), Color(0xFF5C0F0B)),
    safe: Tone(Color(0xFF14532D), Color(0xFFFFFFFF), Color(0xFF0A3019)),
    off: Tone(Color(0xFFDDE1E6), Color(0xFF3D4753), Color(0xFF5B6572)),
    meterTrack: Color(0xFFDDE1E6),
    meterFill: Color(0xFF111820),
  );

  static const AiredColours daylight = AiredColours(
    page: Color(0xFFFFFFFF),
    surface: Color(0xFFFFFFFF),
    text: Color(0xFF000000),
    muted: Color(0xFF1A1A1A),
    line: Color(0xFF000000),
    focus: Color(0xFF0033CC),
    focusInner: Color(0xFFFFFFFF),
    urgent: Tone(Color(0xFF6B0000), Color(0xFFFFFFFF), Color(0xFF000000)),
    caution: Tone(Color(0xFFFFD400), Color(0xFF000000), Color(0xFF000000)),
    note: Tone(Color(0xFF002A7A), Color(0xFFFFFFFF), Color(0xFF000000)),
    good: Tone(Color(0xFF003D1A), Color(0xFFFFFFFF), Color(0xFF000000)),
    plain: Tone(Color(0xFFFFFFFF), Color(0xFF000000), Color(0xFF000000)),
    main: Tone(Color(0xFF002A7A), Color(0xFFFFFFFF), Color(0xFF000000)),
    danger: Tone(Color(0xFF6B0000), Color(0xFFFFFFFF), Color(0xFF000000)),
    safe: Tone(Color(0xFF003D1A), Color(0xFFFFFFFF), Color(0xFF000000)),
    off: Tone(Color(0xFFE6E6E6), Color(0xFF1A1A1A), Color(0xFF000000)),
    meterTrack: Color(0xFFE6E6E6),
    meterFill: Color(0xFF000000),
  );
}

/// One look: its colours, its sizes and its text styles.
///
/// Sizes are in logical points before the device's text size is applied. Text grows with
/// the device's setting (up to double: [AiredTheme] stops it there); boxes have a smallest
/// size and grow with their text, so nothing is clipped.
class AiredLook {
  const AiredLook({required this.kind, required this.colours, this.phone = false});

  factory AiredLook.of(AiredLookKind kind, {bool phone = false}) => AiredLook(
        kind: kind,
        phone: phone,
        colours: switch (kind) {
          AiredLookKind.dark => AiredColours.dark,
          AiredLookKind.light => AiredColours.light,
          AiredLookKind.daylight => AiredColours.daylight,
        },
      );

  final AiredLookKind kind;
  final AiredColours colours;

  /// A phone layout: on-air controls may be 56 points instead of 64 (design 15).
  final bool phone;

  /// The smallest width and height of an on-air control.
  double get target => phone ? 56 : 64;

  /// The smallest space between two controls. Stop is never next to Skip without it.
  double get gap => 12;
  double get pad => 16;
  double get radius => 10;

  /// Edges are heavier in daylight so shapes still read in the sun.
  double get edge => kind == AiredLookKind.daylight ? 3 : 2;
  /// The width of each of the focus mark's two rings.
  double get focusEdge => 3;

  TextStyle get body => TextStyle(color: colours.text, fontSize: 18, height: 1.35);
  TextStyle get small => TextStyle(color: colours.muted, fontSize: 15, height: 1.3);

  /// The small capital headings: WHAT HAPPENED, LEVEL, NEXT TIMED ITEM.
  TextStyle get heading => TextStyle(
        color: colours.muted,
        fontSize: 14,
        height: 1.3,
        fontWeight: FontWeight.w700,
        letterSpacing: 0.6,
      );

  /// The words on a control.
  TextStyle get control =>
      const TextStyle(fontSize: 20, height: 1.2, fontWeight: FontWeight.w700);

  /// State words: URGENT, OK, TOO LOUD.
  TextStyle get state => TextStyle(
        color: colours.text,
        fontSize: 20,
        height: 1.2,
        fontWeight: FontWeight.w800,
      );

  /// The countdown's figures. A screen that must be read at 2 m passes its own size.
  TextStyle get figure => TextStyle(
        color: colours.text,
        fontSize: 56,
        height: 1.05,
        fontWeight: FontWeight.w700,
        fontFeatures: const [FontFeature.tabularFigures()],
      );
}

/// Gives the parts below it their look, and holds the device's text size at double.
class AiredTheme extends StatelessWidget {
  const AiredTheme({super.key, required this.look, required this.child});

  final AiredLook look;
  final Widget child;

  /// The most the device's text size setting is followed (design 15).
  static const double mostTextScale = 2;

  static AiredLook of(BuildContext context) {
    final found = context.dependOnInheritedWidgetOfExactType<_LookScope>();
    assert(found != null, 'No AiredTheme above this widget.'); // not shown
    return found!.look;
  }

  @override
  Widget build(BuildContext context) {
    return _LookScope(
      look: look,
      child: MediaQuery.withClampedTextScaling(
        maxScaleFactor: mostTextScale,
        child: DefaultTextStyle(style: look.body, child: child),
      ),
    );
  }
}

class _LookScope extends InheritedWidget {
  const _LookScope({required this.look, required super.child});
  final AiredLook look;

  @override
  bool updateShouldNotify(_LookScope old) =>
      old.look.kind != look.kind || old.look.phone != look.phone;
}

/// Shows its child without colour, as a colour-blind check and for the greyscale golden
/// pictures (design 15).
class Greyscale extends StatelessWidget {
  const Greyscale({super.key, required this.child});
  final Widget child;

  static const ColorFilter _filter = ColorFilter.matrix(<double>[
    0.2126, 0.7152, 0.0722, 0, 0, //
    0.2126, 0.7152, 0.0722, 0, 0, //
    0.2126, 0.7152, 0.0722, 0, 0, //
    0, 0, 0, 1, 0, //
  ]);

  @override
  Widget build(BuildContext context) => ColorFiltered(colorFilter: _filter, child: child);
}
