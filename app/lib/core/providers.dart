import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'pairing/pairing_store.dart';
import 'pairing/secure_pairing_store.dart';
import 'time/clock.dart';

/// The app core's one-per-app objects. Feature tracks build their providers on these; tests
/// override them (a fake clock, an in-memory pairing store) with `ProviderScope(overrides:)`.
///
/// Per station, a screen makes one `LiveConnection` (contract 7: one connection per station
/// per screen, shared) and one `CommandSender` reading that connection's staleness state.

/// The device's steady clock (contract 8.1).
final clockProvider = Provider<MonotonicClock>((ref) => StopwatchClock());

/// Runs the reconnect backoff and the staleness tick.
final schedulerProvider = Provider<Scheduler>((ref) => const TimerScheduler());

/// The browser build's key from `/app/#key=`, taken (and removed from the address bar) by
/// `main` before the app starts; null elsewhere.
final browserKeyProvider = Provider<String?>((ref) => null);

/// Where pairings are kept: secure storage on a device, memory in the browser build.
final pairingStoreProvider = Provider<PairingStore>((ref) => platformPairingStore());
