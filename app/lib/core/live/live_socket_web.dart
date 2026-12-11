import 'dart:async';

import 'package:web_socket_channel/web_socket_channel.dart';

import 'live_socket.dart';

/// The browser build: a browser cannot set a header on a WebSocket, so the key goes in
/// `token=`, which only this route accepts (contract 3.1, 7). The page is served by the same
/// Aired, so its `Origin` matches.
Future<LiveSocket> openLiveSocket(Uri uri, String key) async {
  final query = uri.query.isEmpty ? 'token=$key' : '${uri.query}&token=$key';
  final channel = WebSocketChannel.connect(uri.replace(query: query));
  try {
    // A browser may wait a long time on a connection that never opens (review M10).
    await channel.ready.timeout(const Duration(seconds: 5));
  } on Object {
    unawaited(channel.sink.close());
    rethrow;
  }
  return _ChannelSocket(channel);
}

class _ChannelSocket implements LiveSocket {
  _ChannelSocket(this._channel);
  final WebSocketChannel _channel;

  @override
  Stream<String> get messages => _channel.stream.where((m) => m is String).cast<String>();

  @override
  Future<void> close() async {
    await _channel.sink.close();
  }
}
