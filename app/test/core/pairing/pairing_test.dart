// Pairing storage behind its interface, the browser build's #key=, and finding Aired on
// the station PC by its settings file (contract 3.2).

import 'dart:convert';
import 'dart:io';

import 'package:aired_app/core/api/address.dart';
import 'package:aired_app/core/api/api_client.dart';
import 'package:aired_app/core/pairing/pairing_store.dart';
import 'package:aired_app/core/pairing/this_pc.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

/// The secure store's logic over a pretend secret.
class FakeSecretStore extends SecretPairingStore {
  String? secret;
  @override
  Future<String?> readSecret() async => secret;
  @override
  Future<void> writeSecret(String value) async => secret = value;
  String? aside;
  @override
  Future<void> keepAside(String value) async => aside = value;
}

final String token = 'c' * 64;
final String key = 'd' * 64;

void main() {
  for (final (name, make) in [
    ('in memory', MemoryPairingStore.new),
    ('in a secret', FakeSecretStore.new),
  ]) {
    group('a pairing store $name', () {
      test('saves, finds, replaces, lists and removes by address', () async {
        final PairingStore s = make();
        const a = AiredAddress('192.168.1.5');
        expect(await s.find(a), isNull);
        await s.save(Pairing(address: a, token: token, screenName: 'Studio tablet'));
        expect((await s.find(a))!.screenName, 'Studio tablet');
        await s.save(Pairing(address: a, token: token, screenName: 'Wall screen'));
        expect(await s.all(), hasLength(1));
        expect((await s.find(a))!.screenName, 'Wall screen');
        await s.save(Pairing(address: const AiredAddress('192.168.1.6'), token: token));
        expect(await s.all(), hasLength(2));
        await s.remove(a);
        expect(await s.find(a), isNull);
        expect(await s.all(), hasLength(1));
      });
    });
  }

  test('the secret is JSON a later version can read, and never the token in toString', () async {
    final s = FakeSecretStore();
    await s.save(Pairing(address: const AiredAddress('10.0.0.2', port: 9000), token: token));
    final list = jsonDecode(s.secret!) as List<Object?>;
    expect((list.single! as Map)['address'], '10.0.0.2:9000');
    expect((await s.all()).single.toString(), isNot(contains(token)));
  });

  test('a damaged secret reads as no pairings, not a crash', () async {
    final s = FakeSecretStore()..secret = '{not json';
    expect(await s.all(), isEmpty);
  });

  test('the browser build takes the key from /app/#key=', () {
    expect(keyFromFragment('key=$key'), key);
    expect(keyFromFragment('x=1&key=$key'), key);
    expect(keyFromFragment('key=short'), isNull);
    expect(keyFromFragment(''), isNull);
  });

  group('finding Aired on this PC (contract 3.2)', () {
    late Map<String, String> files;
    ThisPcFinder finder(HostOs os, [Map<String, String> env = const {}]) =>
        ThisPcFinder(os: os, environment: env, readFile: (p) async => files[p]);

    setUp(() => files = {});

    test('Linux, Plan 4 keys: the settings, the port file and operator.key', () async {
      files = {
        '/etc/aired/aired.json': jsonEncode({
          'runtime_dir': '/run/aired',
          'keys_dir': '/var/lib/aired/keys',
          'api': {'listen': '127.0.0.1', 'port': 0},
          'stations': <Object?>[],
        }),
        '/run/aired/api-port': '8788\n',
        '/var/lib/aired/keys/operator.key': '$key\n',
      };
      final r = await finder(HostOs.linux).find() as FoundOnThisPc;
      expect(r.aired.address.text, '127.0.0.1:8788');
      expect(r.aired.key, key);
    });

    test('as built today: no keys_dir, the key is runtime_dir/api-token', () async {
      files = {
        '/Library/Application Support/Aired/aired.json': jsonEncode({'runtime_dir': '/tmp/aired'}),
        '/tmp/aired/api-port': '8787',
        '/tmp/aired/api-token': key,
      };
      final r = await finder(HostOs.macos).find() as FoundOnThisPc;
      expect(r.aired.address.text, '127.0.0.1:8787');
    });

    test('Windows: ProgramData, backslashes, relative folders, every address', () async {
      files = {
        r'D:\Data\Aired\aired.json': jsonEncode({
          'runtime_dir': 'run',
          'api': {'listen': '0.0.0.0', 'port': 8787},
        }),
        r'D:\Data\Aired\run\api-token': key,
      };
      final r = await finder(HostOs.windows, {'ProgramData': r'D:\Data'}).find() as FoundOnThisPc;
      expect(r.aired.address.text, '127.0.0.1:8787', reason: 'no port file: the settings port');
    });

    test('AIRED_SETTINGS wins', () async {
      files = {
        '/opt/a.json': jsonEncode({'runtime_dir': '/r'}),
        '/r/api-token': key,
      };
      expect(await finder(HostOs.linux, {'AIRED_SETTINGS': '/opt/a.json'}).find(),
          isA<FoundOnThisPc>());
    });

    test('no settings file: not on this PC', () async {
      final r = await finder(HostOs.linux).find() as NotOnThisPc;
      expect(r.settingsFound, isFalse);
      expect(r.message, Words.noAiredOnThisPc);
    });

    test('settings but no key yet: Aired may be starting', () async {
      files = {'/etc/aired/aired.json': jsonEncode({'runtime_dir': '/run/aired'})};
      final r = await finder(HostOs.linux).find() as NotOnThisPc;
      expect(r.settingsFound, isTrue);
      expect(r.message, Words.airedKeyMissing);
    });

    test('a settings file that cannot be read says so', () async {
      files = {'/etc/aired/aired.json': '{"runtime_dir": 5}'};
      final r = await finder(HostOs.linux).find() as NotOnThisPc;
      expect(r.message, contains('/etc/aired/aired.json'));
    });

    test('the key source reads again each time and says why when there is none', () async {
      files = {
        '/etc/aired/aired.json': jsonEncode({'runtime_dir': '/run/aired'}),
        '/run/aired/api-token': key,
      };
      final source = finder(HostOs.linux).keySource();
      expect(await source(), key);
      files['/run/aired/api-token'] = 'e' * 64; // Aired restarted with a new key
      expect(await source(), 'e' * 64);
      files.remove('/run/aired/api-token');
      expect(source(), throwsA(isA<KeyUnavailable>()));
    });

    test('M11: a Windows folder starting with a backslash is on the settings drive', () async {
      files = {
        r'D:\Data\Aired\aired.json': jsonEncode({'runtime_dir': r'\aired-run'}),
        r'D:\aired-run\api-token': key,
      };
      expect(await finder(HostOs.windows, {'ProgramData': r'D:\Data'}).find(),
          isA<FoundOnThisPc>());
    });

    test('M5: a key file that cannot be read is "no key", never a crash', () async {
      final f = ThisPcFinder(
        os: HostOs.linux,
        environment: const {},
        readFile: (p) async => throw const FileSystemException('in use'),
      );
      expect(f.keySource()(), throwsA(isA<KeyUnavailable>()));
    });

    test('a browser finds nothing', () async {
      expect(await finder(HostOs.other).find(), isA<NotOnThisPc>());
    });
  });

  group('M8: secret storage does not lose pairings', () {
    final a = Pairing(address: const AiredAddress('192.168.1.5'), token: token);
    final b = Pairing(address: const AiredAddress('192.168.1.6'), token: token);

    test('two saves at once both stay', () async {
      final store = FakeSecretStore();
      await Future.wait([store.save(a), store.save(b)]);
      expect((await store.all()).map((p) => p.address.host), unorderedEquals(['192.168.1.5', '192.168.1.6']));
    });

    test('a damaged secret is kept aside before the next save writes over it', () async {
      final store = FakeSecretStore()..secret = '[{"address": "192.168.1.9", "tok';
      expect(await store.all(), isEmpty);
      await store.save(a);
      expect(store.aside, '[{"address": "192.168.1.9", "tok');
      expect((await store.all()).single.address.host, '192.168.1.5');
    });

    test('storage failing to read answers no pairings, never a crash', () async {
      final store = ThrowingSecretStore();
      expect(await store.all(), isEmpty);
      await expectLater(store.save(a), throwsA(isA<PairingNotSaved>()));
    });
  });
}

class ThrowingSecretStore extends SecretPairingStore {
  @override
  Future<String?> readSecret() async => throw StateError('keychain locked');
  @override
  Future<void> writeSecret(String value) async => throw StateError('keychain locked');
  @override
  Future<void> keepAside(String value) async {}
}
