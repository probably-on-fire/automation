import 'dart:async';
import 'dart:convert';

import '../api/address.dart';
import '../json/json_fields.dart';

/// What a screen keeps about one Aired it is paired with (contract 3.5): where it is, the
/// screen token it was given, and what it was called. The token appears in the pairing
/// answer once and never again, so it is kept here.
class Pairing {
  const Pairing({
    required this.address,
    required this.token,
    this.screenId,
    this.screenName,
  });

  factory Pairing.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    final address = AiredAddress.tryParse(f.str('address'));
    if (address == null) throw ModelError(f.at('address'), 'not an address');
    return Pairing(
      address: address,
      token: f.str('token'),
      screenId: f.strOrNull('screen_id'),
      screenName: f.strOrNull('screen_name'),
    );
  }

  final AiredAddress address;

  /// 64 hex characters. A secret: never logged, never shown.
  final String token;
  final String? screenId;
  final String? screenName;

  Map<String, Object?> toJson() => {
        'address': address.text,
        'token': token,
        'screen_id': screenId,
        'screen_name': screenName,
      };

  @override
  String toString() => 'Pairing(${address.text}, ${screenName ?? '-'})';
}

/// Where pairings are kept. On a phone or PC: the device's secure storage
/// ([SecurePairingStore]). In the browser build: for this browser session only
/// ([MemoryPairingStore], with the key taken from `/app/#key=`, contract 3.2). In tests: in
/// memory.
abstract interface class PairingStore {
  Future<List<Pairing>> all();
  Future<Pairing?> find(AiredAddress address);

  /// Adds or replaces the pairing for its address.
  Future<void> save(Pairing pairing);
  Future<void> remove(AiredAddress address);
}

/// Pairings in memory: tests, and the browser build (which keeps a key for the browser
/// session only).
class MemoryPairingStore implements PairingStore {
  final Map<AiredAddress, Pairing> _byAddress = {};

  @override
  Future<List<Pairing>> all() async => List.unmodifiable(_byAddress.values);

  @override
  Future<Pairing?> find(AiredAddress address) async => _byAddress[address];

  @override
  Future<void> save(Pairing pairing) async => _byAddress[pairing.address] = pairing;

  @override
  Future<void> remove(AiredAddress address) async => _byAddress.remove(address);
}

/// One secret holding all pairings as JSON. [SecurePairingStore] keeps it in the device's
/// secure storage; this part is plain Dart so it is tested without a device.
///
/// - Changes are made one at a time, so two saves at once never lose one (review M8).
/// - A secret that cannot be read is answered as "no pairings", and before anything is
///   written over it, it is kept aside ([keepAside]) so the pairings in it are not lost.
/// - Storage errors never reach a screen as a crash: reading answers nothing, and a save
///   that could not be made throws [PairingNotSaved] for the pairing screen to say so.
abstract class SecretPairingStore implements PairingStore {
  static const String secretName = 'aired.pairings.v1';
  static const String asideName = 'aired.pairings.v1.damaged';

  Future<String?> readSecret();
  Future<void> writeSecret(String value);

  /// Keeps a secret that could not be read under [asideName].
  Future<void> keepAside(String value);

  Future<void> _queue = Future.value();

  Future<T> _inTurn<T>(Future<T> Function() run) {
    final done = Completer<T>();
    _queue = _queue.then((_) async {
      try {
        done.complete(await run());
      } on Object catch (e, s) {
        done.completeError(e, s);
      }
    });
    return done.future;
  }

  /// The pairings kept, and the text if it could not be read.
  Future<(Map<AiredAddress, Pairing>, String?)> _load() async {
    final String? text;
    try {
      text = await readSecret();
    } on Object {
      return (<AiredAddress, Pairing>{}, null);
    }
    if (text == null || text.isEmpty) return (<AiredAddress, Pairing>{}, null);
    try {
      final list = readList(jsonDecode(text), 'pairings', Pairing.fromJson);
      return ({for (final p in list) p.address: p}, null);
    } on Object {
      return (<AiredAddress, Pairing>{}, text);
    }
  }

  Future<void> _store(Map<AiredAddress, Pairing> byAddress, String? damaged) async {
    try {
      if (damaged != null) await keepAside(damaged);
      await writeSecret(jsonEncode([for (final p in byAddress.values) p.toJson()]));
    } on Object {
      throw const PairingNotSaved();
    }
  }

  @override
  Future<List<Pairing>> all() => _inTurn(() async => (await _load()).$1.values.toList());

  @override
  Future<Pairing?> find(AiredAddress address) => _inTurn(() async => (await _load()).$1[address]);

  @override
  Future<void> save(Pairing pairing) => _inTurn(() async {
        final (all, damaged) = await _load();
        all[pairing.address] = pairing;
        await _store(all, damaged);
      });

  @override
  Future<void> remove(AiredAddress address) => _inTurn(() async {
        final (all, damaged) = await _load();
        if (all.remove(address) != null) await _store(all, damaged);
      });
}

/// The device could not keep a pairing.
class PairingNotSaved implements Exception {
  const PairingNotSaved();
  String get message => 'This device could not save the pairing. Try pairing again.';
  @override
  String toString() => 'PairingNotSaved';
}

/// The browser build's key (contract 3.2): Aired's page opens `/app/#key=<key>`. Returns the
/// key from [fragment] (the part after `#`), or null. The shell keeps it for the browser
/// session and removes it from the address bar.
String? keyFromFragment(String fragment) {
  for (final part in fragment.split('&')) {
    if (part.startsWith('key=')) {
      final key = part.substring(4);
      return RegExp(r'^[0-9a-fA-F]{64}$').hasMatch(key) ? key : null;
    }
  }
  return null;
}
