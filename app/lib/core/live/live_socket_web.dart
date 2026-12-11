import 'dart:async';

import 'package:web_socket_channel/web_socket_channel.dart';

import 'live_socket.dart';

/// The browser build: a browser cannot set a header on a WebSocket, so the key goes in
/// `token=`, which only this route accepts (contract 3.1, 7). The page is served by the same
/// Aired, so its `Origin` matches.
Future<LiveSocket> openLiveSocket(Uri uri, String key) async {
  final query = uri.query.isEmpty ? 'token=$key' : '${uri.query}&token=$key';
  final channel = WebSocketChannel.connect(uri.replace(query: query));
  await channel.ready;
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
