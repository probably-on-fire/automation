import 'live_socket_io.dart' if (dart.library.js_interop) 'live_socket_web.dart' as platform;

/// One open live status connection (contract 7): text messages in; the client sends
/// nothing (pings are answered by the WebSocket library).
abstract interface class LiveSocket {
  /// Each text message as it arrives. Done when the connection ends.
  Stream<String> get messages;

  Future<void> close();
}

/// Opens the live status at [uri] with [key]. Completes when the connection is open; fails
/// (with any error) when it cannot be opened.
typedef LiveSocketOpener = Future<LiveSocket> Function(Uri uri, String key);

/// The platform's way:
/// - an installed app sends the `Authorization` header and no `Origin` (contract 7);
/// - a browser cannot put a header on a WebSocket, so the browser build adds `token=` to the
///   address, the one form this route (and no other) accepts.
const LiveSocketOpener openLiveSocket = platform.openLiveSocket;
