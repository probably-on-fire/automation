import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:http/http.dart' as http;

import 'build_info.dart';
import 'core/api/address.dart';
import 'core/api/api_client.dart';
import 'core/live/live_connection.dart';
import 'core/live/live_socket.dart';
import 'core/pairing/browser_key.dart';
import 'core/pairing/browser_key_io.dart'
    if (dart.library.js_interop) 'core/pairing/browser_key_web.dart' // not shown
    as browser;
import 'core/pairing/pairing_store.dart';
import 'core/pairing/this_pc.dart';
import 'core/providers.dart';
import 'features/aired/aired_screen.dart';
import 'features/alarms/alarms_screen.dart';
import 'features/board/board_controller.dart';
import 'features/board/board_screen.dart';
import 'features/board/board_words.dart';
import 'features/board/station_session.dart';
import 'ui/gallery.dart';
import 'ui/parts/big_button.dart';
import 'ui/theme/aired_theme.dart';
import 'words/words.dart';

/// Where the app found a station to show when it started, before asking anyone.
class StartFound {
  const StartFound(this.address, {this.key, this.onStationPc = false});
  final AiredAddress address;

  /// Null when the address is known but the key is not (a browser page opened without
  /// `#key=`): the person is asked for it.
  final KeySource? key;

  /// Found through Aired's own files on this PC: the key is read again before each request.
  final bool onStationPc;
}

/// Finds the station at start-up. Tests override it.
///
/// - **Browser build:** the page's own origin (Aired serves the app at `/app/`, and a
///   browser may only talk to the Aired that served it) and the key taken from `#key=`.
/// - **On the station PC:** Aired's own settings and key file (contract 3.2).
/// - **Otherwise:** the pairing this device saved last time, if any.
final stationFinderProvider = Provider<Future<StartFound?> Function()>((ref) {
  return () async {
    if (kIsWeb) {
      final address = addressOfPage(Uri.base);
      if (address == null) return null;
      final key = ref.read(browserKeyProvider);
      return StartFound(address, key: key == null ? null : () async => key);
    }
    try {
      final finder = ThisPcFinder.platform();
      final found = await finder.find();
      if (found is FoundOnThisPc) {
        return StartFound(found.aired.address, key: finder.keySource(), onStationPc: true);
      }
    } on Object {
      // No Aired on this PC that can be read: go on to a saved pairing.
    }
    try {
      final saved = await ref.read(pairingStoreProvider).all();
      if (saved.isNotEmpty) {
        final first = saved.first;
        return StartFound(first.address, key: () async => first.token);
      }
    } on Object {
      // The device's storage could not be read: ask.
    }
    return null;
  };
});

/// How the live status is opened, the HTTP client and the wall clock: the platform's own,
/// unless a test gives others.
final liveSocketOpenerProvider = Provider<LiveSocketOpener>((ref) => openLiveSocket);
final httpClientProvider = Provider<http.Client? Function()>((ref) => () => null);
final wallClockProvider = Provider<WallClock>((ref) => DateTime.now);

/// The address of the Aired that served this page: the page's own host and port.
AiredAddress? addressOfPage(Uri page) {
  if (page.host.isEmpty) return null;
  final host = page.host.contains(':') ? '[${page.host}]' : page.host;
  return AiredAddress.tryParse('$host:${page.port}');
}

/// Where `web/flutter_bootstrap.js` leaves a key it took out of the address bar, in the
/// tab's own session storage, for the app to take over.
const String arrivingKeySessionName = 'aired.key.arriving'; // not shown

/// The browser build's key at start-up (contract 3.2). Null when there is none, or when
/// this is not a browser.
///
/// 1. A key still in the address (the bootstrap script did not run) is taken out of the
///    address bar and the history by the app core, and kept for the session.
/// 2. A key the bootstrap script handed over is taken, **its hand-over entry is blanked at
///    once**, and it is kept where the core keeps the session's key. It wins over a key
///    kept from earlier: it is the newer one.
/// 3. Otherwise the key kept for this browser session (a reload).
String? takeArrivingKey([BrowserPage? page]) {
  final p = page ?? browser.thisPage();
  if (p == null) return null;
  final kept = takeBrowserKey(p);
  final arriving = p.readSession(arrivingKeySessionName);
  if (arriving == null || arriving.isEmpty) return kept;
  p.writeSession(arrivingKeySessionName, '');
  if (keyFromFragment('key=$arriving') == null) return kept; // not shown
  p.writeSession(browserKeySessionName, arriving);
  return arriving;
}

enum _Stage { looking, asking, running }

/// The app's shell (track APP-A9, as far as the first slice needs): start-up, one station,
/// the app's lifecycle, and moving between the board, the alarms and what aired.
///
/// - It makes the station's one [StationSession] (its live connection and command sender).
/// - **Lifecycle:** when the app is hidden the session is told `suspended()`, when it shows
///   again `resumed()`: the screen is not live at once, and until a fresh status arrives.
/// - **Navigation:** every move between screens is reported to the command sender
///   (`navigatedAway`), so nothing pressed on one screen can be sent from another.
///
/// Built on Flutter's widgets library only (no Material package: not on the approved list).
class AiredApp extends ConsumerStatefulWidget {
  const AiredApp({super.key});

  @override
  ConsumerState<AiredApp> createState() => _AiredAppState();
}

class _AiredAppState extends ConsumerState<AiredApp> with WidgetsBindingObserver {
  final GlobalKey<NavigatorState> _navigator = GlobalKey<NavigatorState>();
  late final _Moves _moves = _Moves(() => _session?.navigatedAway());
  late final AppLifecycleListener _lifecycle;
  final ValueNotifier<int> _changed = ValueNotifier(0);

  _Stage _stage = _Stage.looking;
  StationSession? _session;
  BoardController? _controller;
  String? _message;
  String _address = '';
  bool _busy = false;
  bool _disposed = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _lifecycle = AppLifecycleListener(
      // Hidden (another app in front on a phone, the tab in the background, the window
      // minimised): the picture can no longer be trusted. A window that merely loses the
      // keyboard focus is still seen, so it stays live.
      onHide: () => _session?.suspended(),
      onShow: () => _session?.resumed(),
    );
    unawaited(_start());
  }

  @override
  void dispose() {
    _disposed = true;
    WidgetsBinding.instance.removeObserver(this);
    _lifecycle.dispose();
    _controller?.dispose();
    unawaited(_session?.close());
    _changed.dispose();
    super.dispose();
  }

  void _set(void Function() change) {
    if (_disposed) return;
    change();
    _changed.value++;
  }

  Future<void> _start() async {
    StartFound? found;
    try {
      found = await ref.read(stationFinderProvider)();
    } on Object {
      found = null;
    }
    if (_disposed) return;
    if (found == null) {
      _set(() => _stage = _Stage.asking);
      return;
    }
    _address = found.address.text;
    final key = found.key;
    if (key == null) {
      _set(() => _stage = _Stage.asking);
      return;
    }
    await _open(found.address, key, onStationPc: found.onStationPc);
  }

  Future<void> _open(AiredAddress address, KeySource key, {bool onStationPc = false}) async {
    _set(() {
      _busy = true;
      _message = null;
    });
    final SessionOpening opening;
    try {
      opening = await StationSession.open(
        address: address,
        key: key,
        clock: ref.read(clockProvider),
        scheduler: ref.read(schedulerProvider),
        httpClient: ref.read(httpClientProvider)(),
        openSocket: ref.read(liveSocketOpenerProvider),
        wallClock: ref.read(wallClockProvider),
        onStationPc: onStationPc,
      );
    } on Object {
      _set(() {
        _busy = false;
        _stage = _Stage.asking;
        _message = Words.cannotReachAired(address.text);
      });
      return;
    }
    if (_disposed) {
      if (opening is SessionOpened) unawaited(opening.session.close());
      return;
    }
    switch (opening) {
      case SessionOpened(:final session):
        // Opened while the app is not in front (a background tab, or hidden meanwhile):
        // the picture is not being looked at, so it is not live until the app is shown.
        final state = WidgetsBinding.instance.lifecycleState;
        if (state == AppLifecycleState.hidden ||
            state == AppLifecycleState.paused ||
            state == AppLifecycleState.detached) {
          session.suspended();
        }
        _set(() {
          _busy = false;
          _session = session;
          _controller = BoardController(session);
          _stage = _Stage.running;
        });
      case SessionNotOpened(:final message):
        _set(() {
          _busy = false;
          _stage = _Stage.asking;
          _message = message;
        });
    }
  }

  /// **Connect** on the connect screen.
  Future<void> _connect(String addressText, String keyText) async {
    final address = AiredAddress.tryParse(addressText);
    if (address == null) {
      _set(() => _message = BoardWords.badAddress);
      return;
    }
    final typed = keyText.trim();
    if (keyFromFragment('key=$typed') == null) { // not shown
      _set(() => _message = BoardWords.badKey);
      return;
    }
    _address = address.text;
    await _open(address, () async => typed);
    if (_stage == _Stage.running && kIsWeb) {
      // Kept for this browser session, as a key that came with the address is: a reload
      // does not ask again.
      browser.thisPage()?.writeSession(browserKeySessionName, typed);
    }
    if (_stage == _Stage.running && !kIsWeb) {
      // Remembered for next time (the browser build keeps a key for its session only).
      try {
        await ref.read(pairingStoreProvider).save(Pairing(address: address, token: typed));
      } on Object {
        // Not saved: the person is asked again next time. Nothing on air depends on it.
      }
    }
  }

  /// **Pair again**: this key is no longer known, so drop the session and ask.
  void _pairAgain() {
    final session = _session;
    final controller = _controller;
    _navigator.currentState?.popUntil((route) => route.isFirst);
    _set(() {
      _session = null;
      _controller = null;
      _stage = _Stage.asking;
      _message = null;
    });
    controller?.dispose();
    unawaited(session?.close());
  }

  void _push(Widget Function(BuildContext context) screen) {
    unawaited(_navigator.currentState?.push(_route(screen)));
  }

  void _back() => unawaited(_navigator.currentState?.maybePop());

  static Route<void> _route(Widget Function(BuildContext context) screen) =>
      PageRouteBuilder<void>(
        // No moving pages: nothing on these screens is animated (design 15).
        transitionDuration: Duration.zero,
        reverseTransitionDuration: Duration.zero,
        pageBuilder: (context, _, _) => screen(context),
      );

  Widget _root(BuildContext context) => ValueListenableBuilder<int>(
        valueListenable: _changed,
        builder: (context, _, _) {
          final session = _session;
          final controller = _controller;
          if (_stage == _Stage.running && session != null && controller != null) {
            return BoardScreen(
              session: session,
              controller: controller,
              onOpenAlarms: _openAlarms,
              onOpenMenu: _openMenu,
              onPairAgain: _pairAgain,
            );
          }
          if (_stage == _Stage.looking) return const _Notice(BoardWords.looking);
          return ConnectScreen(
            address: _address,
            message: _message,
            busy: _busy,
            // Only when the page really came without its key.
            browser: kIsWeb && ref.read(browserKeyProvider) == null,
            // A browser page can only talk to the Aired that served it.
            addressLocked: kIsWeb && _address.isNotEmpty,
            onConnect: _connect,
          );
        },
      );

  void _openAlarms() {
    final session = _session;
    if (session == null) return;
    _push((_) => AlarmsScreen(session: session, onBack: _back, onPairAgain: _pairAgain));
  }

  void _openAired() {
    final session = _session;
    if (session == null) return;
    _push((_) => AiredScreen(session: session, onBack: _back, onPairAgain: _pairAgain));
  }

  void _openMenu() {
    final session = _session;
    if (session == null) return;
    _push(
      (_) => MenuScreen(
        address: session.address.text,
        onBoard: _back,
        onAired: () {
          _navigator.currentState?.pop();
          _openAired();
        },
        onAlarms: () {
          _navigator.currentState?.pop();
          _openAlarms();
        },
        // The parts gallery is for people building the app: debug builds only.
        onGallery: kDebugMode ? () => _push((_) => AiredGallery(onClose: _back)) : null,
      ),
    );
  }

  /// The system's "back" (Android's back button): go back one screen, if there is one.
  @override
  Future<bool> didPopRoute() async => await _navigator.currentState?.maybePop() ?? false;

  @override
  Widget build(BuildContext context) {
    // The app keeps its own Navigator instead of the one `WidgetsApp` would make, for the
    // browser build's sake. `WidgetsApp`'s navigator starts at the page's `#fragment` as a
    // route name and reports route names back to the browser, which writes them into the
    // address bar and the history. The fragment is where the key arrives (`#key=`), and
    // the app core has already taken it out of both (contract 3.2): this navigator never
    // reads the fragment and never reports anything, so the key cannot come back.
    return WidgetsApp(
      title: Words.appName,
      color: AiredColours.dark.page,
      debugShowCheckedModeBanner: false,
      builder: (context, _) => AiredTheme(
        // Dark by default (design 15); phone sizes on a small screen.
        look: AiredLook.of(
          AiredLookKind.dark,
          phone: MediaQuery.sizeOf(context).shortestSide < 600,
        ),
        child: Navigator(
          key: _navigator,
          observers: [_moves],
          reportsRouteUpdateToEngine: false,
          onGenerateInitialRoutes: (navigator, initialRoute) => [_route(_root)],
          onGenerateRoute: (settings) => _route(_root),
        ),
      ),
    );
  }
}

/// Tells the session about every move between screens.
class _Moves extends NavigatorObserver {
  _Moves(this._moved);
  final void Function() _moved;

  @override
  void didPush(Route<dynamic> route, Route<dynamic>? previousRoute) => _moved();

  @override
  void didPop(Route<dynamic> route, Route<dynamic>? previousRoute) => _moved();

  @override
  void didRemove(Route<dynamic> route, Route<dynamic>? previousRoute) => _moved();

  @override
  void didReplace({Route<dynamic>? newRoute, Route<dynamic>? oldRoute}) => _moved();
}

class _Notice extends StatelessWidget {
  const _Notice(this.words);
  final String words;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    return ColoredBox(
      color: look.colours.page,
      child: Center(
        child: Padding(
          padding: EdgeInsets.all(look.pad * 2),
          child: Text(words, style: look.state),
        ),
      ),
    );
  }
}

/// "Connect to a station": the address of the station PC and the key, for a screen that
/// could not find its station by itself. Pairing by a short code comes with track APP-A6.
class ConnectScreen extends StatefulWidget {
  const ConnectScreen({
    super.key,
    required this.address,
    required this.onConnect,
    this.message,
    this.busy = false,
    this.browser = false,
    this.addressLocked = false,
  });

  /// The address to start with (the page's own, in a browser).
  final String address;
  final String? message;
  final bool busy;
  final bool browser;

  /// The address cannot be changed (the browser build: the page's own Aired).
  final bool addressLocked;
  final void Function(String address, String key) onConnect;

  @override
  State<ConnectScreen> createState() => _ConnectScreenState();
}

class _ConnectScreenState extends State<ConnectScreen> {
  late final TextEditingController _address = TextEditingController(text: widget.address);
  final TextEditingController _key = SecretTextController();

  @override
  void dispose() {
    _address.dispose();
    _key.dispose();
    super.dispose();
  }

  void _go() => widget.onConnect(_address.text, _key.text);

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final message = widget.message;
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
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Semantics(
                    header: true,
                    child: Text(
                      BoardWords.connectTitle,
                      style: look.state.copyWith(fontSize: 28),
                    ),
                  ),
                  SizedBox(height: look.gap),
                  Text(
                    widget.browser ? BoardWords.connectBodyBrowser : BoardWords.connectBody,
                    style: look.body,
                  ),
                  SizedBox(height: look.pad),
                  PlainField(
                    label: BoardWords.addressLabel,
                    hint: BoardWords.addressHint,
                    controller: _address,
                    readOnly: widget.addressLocked,
                    keyboardType: TextInputType.url,
                    onSubmitted: _go,
                  ),
                  SizedBox(height: look.gap),
                  PlainField(
                    label: BoardWords.keyLabel,
                    controller: _key,
                    // A keyboard that does not suggest or learn what is typed.
                    keyboardType: TextInputType.visiblePassword,
                    onSubmitted: _go,
                  ),
                  SizedBox(height: look.pad),
                  if (message != null) ...[
                    Semantics(
                      liveRegion: true,
                      child: Text(message, style: look.body.copyWith(fontWeight: FontWeight.w700)),
                    ),
                    SizedBox(height: look.pad),
                  ],
                  Align(
                    alignment: Alignment.centerLeft,
                    child: BigButton.local(
                      label: widget.busy ? BoardWords.connecting : BoardWords.connect,
                      onPressed: widget.busy ? null : _go,
                    ),
                  ),
                  SizedBox(height: look.pad),
                  Text(BoardWords.version(versionText), style: look.small),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Holds a key being typed and draws a dot for each letter of it instead of the letter.
///
/// Used in place of Flutter's `obscureText`, on purpose: in a browser `obscureText` makes
/// an `<input type="password">`, which browsers offer to save in their password manager.
/// With this, the field is an ordinary one with autofill off, and the key is still never
/// drawn on the screen.
class SecretTextController extends TextEditingController {
  static const String dot = '\u2022';

  @override
  TextSpan buildTextSpan({
    required BuildContext context,
    TextStyle? style,
    required bool withComposing,
  }) =>
      TextSpan(style: style, text: dot * text.length);
}

/// One line of typing with its label above it, built on the widgets library alone.
class PlainField extends StatefulWidget {
  const PlainField({
    super.key,
    required this.label,
    required this.controller,
    this.hint,
    this.readOnly = false,
    this.keyboardType = TextInputType.text,
    this.onSubmitted,
  });

  final String label;
  final String? hint;
  final TextEditingController controller;

  final bool readOnly;
  final TextInputType keyboardType;
  final VoidCallback? onSubmitted;

  @override
  State<PlainField> createState() => _PlainFieldState();
}

class _PlainFieldState extends State<PlainField> {
  final FocusNode _focus = FocusNode();

  @override
  void initState() {
    super.initState();
    _focus.addListener(_redraw);
  }

  void _redraw() => setState(() {});

  @override
  void dispose() {
    _focus
      ..removeListener(_redraw)
      ..dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final c = look.colours;
    final secret = widget.controller is SecretTextController;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(widget.label, style: look.heading),
        if (widget.hint != null) Text(widget.hint!, style: look.small),
        SizedBox(height: look.gap * 0.5),
        Semantics(
          textField: true,
          label: widget.label,
          // A key is never read out: the reader is told it is hidden.
          obscured: secret,
          excludeSemantics: secret,
          onTap: secret ? _focus.requestFocus : null,
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: _focus.requestFocus,
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: c.surface,
                border: Border.all(
                  color: _focus.hasFocus ? c.focus : c.line,
                  width: _focus.hasFocus ? look.focusEdge : look.edge,
                ),
                borderRadius: BorderRadius.circular(look.radius),
              ),
              child: Padding(
                padding: EdgeInsets.symmetric(horizontal: look.pad, vertical: look.gap),
                child: EditableText(
                  controller: widget.controller,
                  focusNode: _focus,
                  style: look.body,
                  cursorColor: c.text,
                  backgroundCursorColor: c.muted,
                  selectionColor: c.note.bg,
                  readOnly: widget.readOnly,
                  autocorrect: false,
                  enableSuggestions: false,
                  enableIMEPersonalizedLearning: false,
                  // Never offered to the browser's or the device's autofill or password
                  // manager (a key is not a password to be saved and offered elsewhere).
                  autofillHints: null,
                  keyboardType: widget.keyboardType,
                  onSubmitted: (_) => widget.onSubmitted?.call(),
                ),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

/// The menu in Simple mode (design 8.0): Board, What aired, Alarms. The screens that are
/// not built yet are not listed.
class MenuScreen extends StatelessWidget {
  const MenuScreen({
    super.key,
    required this.address,
    required this.onBoard,
    required this.onAired,
    required this.onAlarms,
    this.onGallery,
  });

  final String address;
  final VoidCallback onBoard;
  final VoidCallback onAired;
  final VoidCallback onAlarms;
  final VoidCallback? onGallery;

  @override
  Widget build(BuildContext context) {
    final look = AiredTheme.of(context);
    final gap = SizedBox(height: look.gap);
    return ColoredBox(
      color: look.colours.page,
      child: SafeArea(
        child: SingleChildScrollView(
          padding: EdgeInsets.all(look.pad * 2),
          child: Align(
            alignment: Alignment.topLeft,
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 420),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Semantics(
                    header: true,
                    child: Text(BoardWords.menu, style: look.state.copyWith(fontSize: 28)),
                  ),
                  gap,
                  BigButton.local(label: BoardWords.menuBoard, onPressed: onBoard, autofocus: true),
                  gap,
                  BigButton.local(label: BoardWords.menuAired, onPressed: onAired),
                  gap,
                  BigButton.local(label: BoardWords.menuAlarms, onPressed: onAlarms),
                  if (onGallery != null) ...[
                    gap,
                    BigButton.local(label: BoardWords.gallery, onPressed: onGallery),
                  ],
                  SizedBox(height: look.pad),
                  Text(BoardWords.connectedTo(address), style: look.small),
                  Text(BoardWords.version(versionText), style: look.small),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
