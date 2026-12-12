// The app's shell: finding the station at start-up, the connect screen, moving between
// screens, the app's lifecycle, and Pair again. Against a pretend Aired: no network.

import 'dart:io';

import 'package:aired_app/app.dart';
import 'package:aired_app/build_info.dart';
import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/pairing/browser_key.dart';
import 'package:aired_app/core/pairing/pairing_store.dart';
import 'package:aired_app/core/providers.dart';
import 'package:aired_app/features/board/board_words.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

import 'features/support.dart';
import 'ui/support.dart' show spoken;

void main() {
  late PretendStation aired;
  late MemoryPairingStore store;

  setUp(() {
    aired = PretendStation();
    store = MemoryPairingStore();
  });

  Future<void> run(WidgetTester tester, StartFound? found) async {
    await tester.binding.setSurfaceSize(const Size(1280, 800));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    addTearDown(aired.close);
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          stationFinderProvider.overrideWithValue(() async => found),
          clockProvider.overrideWithValue(aired.clock),
          schedulerProvider.overrideWithValue(aired.clock),
          httpClientProvider.overrideWithValue(() => aired.httpClient),
          liveSocketOpenerProvider.overrideWithValue(aired.openSocket),
          wallClockProvider.overrideWithValue(aired.clock.wall),
          pairingStoreProvider.overrideWithValue(store),
        ],
        child: const AiredApp(),
      ),
    );
    for (var i = 0; i < 6; i++) {
      await tester.pump();
    }
  }

  StartFound paired() =>
      StartFound(PretendStation.address, key: () async => 'b' * 64);

  Future<void> goLive(WidgetTester tester) => aired.send(tester, statusBody('ws.status.on-air'));

  Future<void> tap(WidgetTester tester, String label) async {
    await tester.tap(button(label).first);
    await tester.pump();
    await tester.pump();
  }

  testWidgets('a station found at start-up: straight to its board, live status opened once',
      (tester) async {
    await run(tester, paired());
    expect(find.text('WXYZ-FM'), findsOneWidget);
    expect(aired.opened, hasLength(1));
    expect(aired.opened.single.path, '/api/v1/stations/wxyz-fm/events');
    await goLive(tester);
    expect(find.text(BoardWords.headOnAir), findsOneWidget);
    expect(find.text('Blue Sky Morning'), findsWidgets);
  });

  testWidgets('no station found: the connect screen; a bad address and a bad key are said '
      'plainly and nothing is asked of any Aired', (tester) async {
    await run(tester, null);
    expect(find.text(BoardWords.connectTitle), findsOneWidget);
    expect(find.text(BoardWords.version(versionText)), findsOneWidget);
    await tester.enterText(find.byType(EditableText).at(0), 'not an address');
    await tap(tester, BoardWords.connect);
    expect(find.text(BoardWords.badAddress), findsOneWidget);
    await tester.enterText(find.byType(EditableText).at(0), '192.168.1.5');
    await tester.enterText(find.byType(EditableText).at(1), 'short');
    await tap(tester, BoardWords.connect);
    expect(find.text(BoardWords.badKey), findsOneWidget);
    expect(aired.gets, isEmpty);
  });

  testWidgets('connecting by address and key opens the board and remembers the pairing; '
      'the key is never shown', (tester) async {
    await run(tester, null);
    await tester.enterText(find.byType(EditableText).at(0), '192.168.1.5');
    await tester.enterText(find.byType(EditableText).at(1), 'b' * 64);
    // The key is never drawn (a dot for each letter), and the field is an ordinary one
    // with autofill off, so no browser offers to save it as a password.
    final field = tester.widget<EditableText>(find.byType(EditableText).at(1));
    expect(field.controller, isA<SecretTextController>());
    expect(field.obscureText, isFalse);
    expect(field.autofillHints, isNull);
    final drawn = field.controller.buildTextSpan(
      context: tester.element(find.byType(EditableText).at(1)),
      withComposing: false,
    );
    expect(drawn.toPlainText(), SecretTextController.dot * 64);
    expect(spoken(tester), isNot(contains('b' * 64)));
    await tap(tester, BoardWords.connect);
    await tester.pump();
    await tester.pump();
    expect(find.text('WXYZ-FM'), findsOneWidget);
    final saved = await store.find(const AiredAddress('192.168.1.5'));
    expect(saved?.token, 'b' * 64);
    expect(find.textContaining('b' * 64), findsNothing);
  });

  testWidgets('a key Aired does not accept: back on the connect screen, saying so',
      (tester) async {
    aired.getAnswers['/me'] = 'error.401.no-token';
    await run(tester, paired());
    expect(find.text(BoardWords.connectTitle), findsOneWidget);
    expect(find.text(BoardWords.keyRefused), findsOneWidget);
    expect(aired.opened, isEmpty);
  });

  testWidgets('Aired cannot be reached: the connect screen says where it looked',
      (tester) async {
    aired.getAnswers['/me'] = 'connection-fails';
    await run(tester, paired());
    expect(find.text(BoardWords.connectTitle), findsOneWidget);
    expect(find.textContaining('192.168.1.5'), findsWidgets);
  });

  testWidgets('a browser page opened without its key: the address is filled in, the key '
      'is asked for', (tester) async {
    await run(tester, const StartFound(PretendStation.address));
    expect(find.text(BoardWords.connectTitle), findsOneWidget);
    expect(
      tester.widget<EditableText>(find.byType(EditableText).at(0)).controller.text,
      PretendStation.address.text,
    );
  });

  testWidgets('the menu leads to What aired and Alarms and back; one live connection serves '
      'every screen', (tester) async {
    await run(tester, paired());
    await goLive(tester);
    await tap(tester, BoardWords.menu);
    expect(find.text(BoardWords.menuAired), findsOneWidget);
    expect(find.textContaining(PretendStation.address.text), findsOneWidget);
    await tap(tester, BoardWords.menuAired);
    await tester.pump();
    expect(find.textContaining(BoardWords.airedTitle), findsWidgets);
    expect(find.text(BoardWords.airedFor('2026-12-11')), findsOneWidget);
    await tap(tester, BoardWords.back);
    expect(find.text(BoardWords.skip), findsOneWidget);
    await tap(tester, BoardWords.whatsWrong);
    await tester.pump();
    expect(find.text(BoardWords.history), findsOneWidget);
    await tap(tester, BoardWords.back);
    expect(find.text(BoardWords.skip), findsOneWidget);
    expect(aired.opened, hasLength(1));
  });

  testWidgets('leaving the board closes an open question: nothing can be sent from it later',
      (tester) async {
    await run(tester, paired());
    await goLive(tester);
    await tap(tester, BoardWords.skip);
    expect(find.text(BoardWords.skipYes), findsOneWidget);
    await tap(tester, BoardWords.menu);
    await tap(tester, BoardWords.menuBoard);
    expect(find.text(BoardWords.skipYes), findsNothing);
    expect(aired.commands, isEmpty);
  });

  testWidgets('the app is hidden: not live at once; shown again: not live until a fresh '
      'status arrives on a new connection', (tester) async {
    await run(tester, paired());
    await goLive(tester);
    expect(find.text(BoardWords.liveWord), findsOneWidget);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    await tester.pump();
    expect(find.text(BoardWords.notLiveWord), findsOneWidget);
    expect(isOn(tester, BoardWords.skip), isFalse);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    await tester.pump();
    expect(find.text(BoardWords.notLiveWord), findsOneWidget);
    expect(aired.opened, hasLength(2));
    await goLive(tester);
    expect(find.text(BoardWords.liveWord), findsOneWidget);
    expect(isOn(tester, BoardWords.skip), isTrue);
  });

  testWidgets('a window that only loses the keyboard focus stays live', (tester) async {
    await run(tester, paired());
    await goLive(tester);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(find.text(BoardWords.liveWord), findsOneWidget);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(aired.opened, hasLength(1));
  });

  testWidgets('Aired no longer knows the key: the whole screen says so; Pair again leads '
      'back to the connect screen', (tester) async {
    await run(tester, paired());
    await goLive(tester);
    aired.commandAnswers.add('error.401.no-token');
    await tap(tester, BoardWords.skip);
    await tap(tester, BoardWords.skipYes);
    await tester.pump();
    await tester.pump();
    expect(find.text(Words.signedOut('WXYZ-FM')), findsOneWidget);
    expect(find.text(BoardWords.skip), findsNothing);
    await tester.tap(find.text(Words.pairAgain));
    await tester.pump();
    await tester.pump();
    expect(find.text(BoardWords.connectTitle), findsOneWidget);
    expect(find.text(Words.signedOut('WXYZ-FM')), findsNothing);
  });

  testWidgets('the page address the app started at is never used as a route, and no route '
      'is ever reported back to the browser (the key arrives in that address)',
      (tester) async {
    final reported = <MethodCall>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.navigation,
      (call) async {
        reported.add(call);
        return null;
      },
    );
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.navigation, null));
    tester.binding.platformDispatcher.defaultRouteNameTestValue = '/key=${'b' * 64}';
    addTearDown(tester.binding.platformDispatcher.clearDefaultRouteNameTestValue);
    await run(tester, paired());
    await goLive(tester);
    expect(find.text(BoardWords.skip), findsOneWidget, reason: 'one board, not one per route');
    await tap(tester, BoardWords.menu);
    await tap(tester, BoardWords.menuAired);
    await tap(tester, BoardWords.back);
    expect(reported.where((c) => c.method.startsWith('route')), isEmpty);
    expect(reported.map((c) => '${c.arguments}').where((a) => a.contains('key=')), isEmpty);
  });

  testWidgets("the system's back goes back one screen", (tester) async {
    await run(tester, paired());
    await goLive(tester);
    await tap(tester, BoardWords.menu);
    expect(find.text(BoardWords.menuAired), findsOneWidget);
    await tester.binding.handlePopRoute();
    await tester.pump();
    await tester.pump();
    expect(find.text(BoardWords.menuAired), findsNothing);
    expect(find.text(BoardWords.skip), findsOneWidget);
  });

  group('the key that arrives with the address (contract 3.2)', () {
    test('a key the bootstrap script handed over is taken, its hand-over entry blanked at '
        'once, and kept for the session', () {
      final page = FakePage()..session[arrivingKeySessionName] = 'a' * 64;
      expect(takeArrivingKey(page), 'a' * 64);
      expect(page.session.containsKey(arrivingKeySessionName), isFalse);
      expect(page.session[browserKeySessionName], 'a' * 64);
      // A reload: the kept key.
      expect(takeArrivingKey(page), 'a' * 64);
    });

    test('a newly arrived key wins over one kept from earlier', () {
      final page = FakePage()
        ..session[browserKeySessionName] = 'a' * 64
        ..session[arrivingKeySessionName] = 'c' * 64;
      expect(takeArrivingKey(page), 'c' * 64);
      expect(page.session[browserKeySessionName], 'c' * 64);
    });

    test('something that is not a key is blanked and not used', () {
      final page = FakePage()..session[arrivingKeySessionName] = 'not a key';
      expect(takeArrivingKey(page), isNull);
      expect(page.session.containsKey(arrivingKeySessionName), isFalse);
      expect(page.session.containsKey(browserKeySessionName), isFalse);
    });

    test('a key still in the address (the script did not run) is taken out of it', () {
      final page = FakePage()..fragment = 'key=${'d' * 64}';
      expect(takeArrivingKey(page), 'd' * 64);
      expect(page.dropped, 1);
    });

    test('the bootstrap script takes the key out of the address before the app is loaded',
        () {
      final js = File('web/flutter_bootstrap.js').readAsStringSync();
      final strip = js.indexOf('history.replaceState(');
      final load = js.indexOf('_flutter.loader.load(');
      expect(strip, greaterThan(0));
      expect(load, greaterThan(strip), reason: 'the key leaves the address bar first');
      expect(js, contains('"$arrivingKeySessionName"'));
      expect(js.contains('console.'), isFalse, reason: 'nothing is logged');
      // Its own text and Flutter's two placeholders are all there is before the loader.
      expect(js.trimLeft().startsWith('// FIRST'), isTrue);
    });
  });

  test('the address of the page that served the app is the address of its Aired', () {
    expect(addressOfPage(Uri.parse('http://192.168.1.5:8787/app/'))?.text, '192.168.1.5:8787');
    expect(addressOfPage(Uri.parse('http://127.0.0.1:8788/app/#x'))?.text, '127.0.0.1:8788');
    expect(addressOfPage(Uri.parse('file:///tmp/index.html')), isNull);
  });

  test('build_info.dart carries the version pubspec.yaml says', () {
    final pubspec = File('pubspec.yaml').readAsStringSync();
    final match = RegExp(r'^version: (\S+)$', multiLine: true).firstMatch(pubspec);
    expect(match, isNotNull);
    expect(appVersion, match!.group(1));
  });
}

/// A pretend browser page.
class FakePage implements BrowserPage {
  @override
  String fragment = '';
  final Map<String, String> session = {};
  int dropped = 0;

  @override
  void dropFragment() {
    dropped++;
    fragment = '';
  }

  @override
  String? readSession(String name) => session[name];

  @override
  void writeSession(String name, String value) => session[name] = value;

  @override
  void removeSession(String name) => session.remove(name);
}
