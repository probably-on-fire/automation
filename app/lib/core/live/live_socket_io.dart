import 'dart:async';

import 'package:web_socket_channel/io.dart';

import 'live_socket.dart';

/// Installed apps: the key in the `Authorization` header, no `Origin`.
Future<LiveSocket> openLiveSocket(Uri uri, String key) async {
  final channel = IOWebSocketChannel.connect(
    uri,
    headers: {'Authorization': 'Bearer $key'},
    connectTimeout: const Duration(seconds: 5),
    // Pings find a connection the network dropped without closing (review I3); the silence
    // watchdog in LiveConnection is the other half.
    pingInterval: const Duration(seconds: 5),
  );
  await channel.ready;
  return _ChannelSocket(channel);
}

class _ChannelSocket implements LiveSocket {
  _ChannelSocket(this._channel);
  final IOWebSocketChannel _channel;

  @override
  Stream<String> get messages => _channel.stream.where((m) => m is String).cast<String>();

  @override
  Future<void> close() async {
    await _channel.sink.close();
  }
}
