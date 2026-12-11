import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

import 'pairing_store.dart';

/// Pairings in the device's secure storage (design 13: "Secrets (tokens) in the device's
/// secure storage"): the Keychain on iPhone and Mac, the Keystore on Android, the
/// Credential Manager on Windows.
class SecurePairingStore extends SecretPairingStore {
  SecurePairingStore([FlutterSecureStorage? storage])
      : _storage = storage ?? const FlutterSecureStorage();

  final FlutterSecureStorage _storage;

  @override
  Future<String?> readSecret() => _storage.read(key: SecretPairingStore.secretName);

  @override
  Future<void> writeSecret(String value) =>
      _storage.write(key: SecretPairingStore.secretName, value: value);

  @override
  Future<void> keepAside(String value) =>
      _storage.write(key: SecretPairingStore.asideName, value: value);
}

/// The store for this platform: secure storage on a device; in the browser build, memory
/// for the browser session (contract 3.2), never the browser's lasting storage.
PairingStore platformPairingStore() => kIsWeb ? MemoryPairingStore() : SecurePairingStore();
