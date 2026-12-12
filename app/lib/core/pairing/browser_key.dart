import 'browser_key_io.dart' if (dart.library.js_interop) 'browser_key_web.dart' as platform;
import 'pairing_store.dart';

/// The page the browser build runs in: just what taking the key needs, so the rule is
/// tested without a browser.
abstract interface class BrowserPage {
  /// The address's part after `#`, without the `#`; empty when there is none.
  String get fragment;

  /// Replaces the address (and its entry in the browser's history) with the same address
  /// without its `#…` part. Nothing is added to history; nothing is loaded.
  void dropFragment();

  /// The browser session's own storage (`sessionStorage`): gone when the tab closes. Null
  /// when nothing is kept or it cannot be read.
  String? readSession(String name);
  void writeSession(String name, String value);

  /// Takes [name] out of the session's storage altogether.
  void removeSession(String name);
}

/// Name of the key in the browser session's storage.
const String browserKeySessionName = 'aired.key';

/// The browser build's key (contract 3.2). Aired's page opens `/app/#key=<key>`:
/// - the key is taken from the address and kept for this browser session only;
/// - the `#key=…` is removed from the address bar and from the browser's history at once,
///   whether or not it was a good key (review I9);
/// - opened again without it (a reload), the key kept for the session is used.
///
/// Null when there is no key, or not in a browser ([page] null).
String? takeBrowserKey([BrowserPage? page]) {
  final p = page ?? platform.thisPage();
  if (p == null) return null;
  final fragment = p.fragment;
  if (fragment.split('&').any((part) => part.startsWith('key='))) {
    p.dropFragment();
    final key = keyFromFragment(fragment);
    if (key != null) {
      p.writeSession(browserKeySessionName, key);
      return key;
    }
  }
  final kept = p.readSession(browserKeySessionName);
  return kept != null && keyFromFragment('key=$kept') != null ? kept : null;
}
