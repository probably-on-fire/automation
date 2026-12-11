/// Where one Aired listens: an IP address (or `localhost`) and a port.
///
/// Aired refuses names other than `127.0.0.1`, `localhost`, `[::1]` and its own address
/// (contract 2.1), so the app connects by IP address.
class AiredAddress {
  const AiredAddress(this.host, {this.port = defaultPort});

  static const int defaultPort = 8787;

  /// An IPv4 address, an IPv6 address without brackets, or `localhost`.
  final String host;
  final int port;

  static final RegExp _ipv4 = RegExp(r'^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$');
  static final RegExp _ipv6 = RegExp(r'^[0-9A-Fa-f:.]+$');

  /// Reads what a person typed: `192.168.1.5`, `192.168.1.5:8787`, `[fe80::1]:8787`,
  /// `localhost`. Null when it is not an address Aired would answer to.
  static AiredAddress? tryParse(String typed) {
    final t = typed.trim();
    String host;
    var port = defaultPort;
    if (t.startsWith('[')) {
      final close = t.indexOf(']');
      if (close < 0) return null;
      host = t.substring(1, close);
      final rest = t.substring(close + 1);
      if (rest.isNotEmpty) {
        if (!rest.startsWith(':')) return null;
        final p = int.tryParse(rest.substring(1));
        if (p == null) return null;
        port = p;
      }
      if (!host.contains(':') || !_ipv6.hasMatch(host)) return null;
    } else {
      final parts = t.split(':');
      if (parts.length > 2) {
        // A bare IPv6 address with no port.
        if (!_ipv6.hasMatch(t)) return null;
        host = t;
      } else {
        host = parts[0];
        if (parts.length == 2) {
          final p = int.tryParse(parts[1]);
          if (p == null) return null;
          port = p;
        }
        if (host != 'localhost') {
          final m = _ipv4.firstMatch(host);
          if (m == null) return null;
          for (var i = 1; i <= 4; i++) {
            if (int.parse(m.group(i)!) > 255) return null;
          }
        }
      }
    }
    if (port < 1 || port > 65535) return null;
    return AiredAddress(host, port: port);
  }

  bool get isIpv6 => host.contains(':');

  /// As a person reads it: `192.168.1.5:8787`.
  String get text => isIpv6 ? '[$host]:$port' : '$host:$port';

  /// An `http://` address on this Aired. [path] starts with `/`; [query] is written exactly
  /// as given (Aired decodes nothing in a path or query: contract 2.2).
  Uri http(String path, [String? query]) => _uri('http', path, query);

  /// A `ws://` address on this Aired, for the live status.
  Uri ws(String path, [String? query]) => _uri('ws', path, query);

  Uri _uri(String scheme, String path, String? query) =>
      Uri.parse('$scheme://$text$path${query == null || query.isEmpty ? '' : '?$query'}');

  /// The built-in status page: the "safe board" (contract 8.5).
  String get safeBoard => 'http://$text/';

  @override
  bool operator ==(Object other) =>
      other is AiredAddress && other.host == host && other.port == port;

  @override
  int get hashCode => Object.hash(host, port);

  @override
  String toString() => text;
}
