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
abstract class SecretPairingStore implements PairingStore {
  static const String secretName = 'aired.pairings.v1';

  Future<String?> readSecret();
  Future<void> writeSecret(String value);

  Future<Map<AiredAddress, Pairing>> _load() async {
    final text = await readSecret();
    if (text == null || text.isEmpty) return {};
    try {
      final list = readList(jsonDecode(text), 'pairings', Pairing.fromJson);
      return {for (final p in list) p.address: p};
    } on ModelError {
      return {};
    } on FormatException {
      return {};
    }
  }

  Future<void> _store(Map<AiredAddress, Pairing> byAddress) =>
      writeSecret(jsonEncode([for (final p in byAddress.values) p.toJson()]));

  @override
  Future<List<Pairing>> all() async => (await _load()).values.toList();

  @override
  Future<Pairing?> find(AiredAddress address) async => (await _load())[address];

  @override
  Future<void> save(Pairing pairing) async {
    final all = await _load();
    all[pairing.address] = pairing;
    await _store(all);
  }

  @override
  Future<void> remove(AiredAddress address) async {
    final all = await _load();
    if (all.remove(address) != null) await _store(all);
  }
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
