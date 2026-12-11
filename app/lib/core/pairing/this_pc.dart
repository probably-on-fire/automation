import 'dart:convert';

import '../../words/words.dart';
import '../api/address.dart';
import '../api/api_client.dart';
import '../json/json_fields.dart';
import 'this_pc_io.dart' if (dart.library.js_interop) 'this_pc_web.dart' as platform;

enum HostOs { windows, macos, linux, other }

/// Aired on this same PC: where it listens, and the person's key.
class ThisPcAired {
  const ThisPcAired(this.address, this.key);
  final AiredAddress address;

  /// A secret: never logged, never shown.
  final String key;
}

sealed class ThisPcResult {
  const ThisPcResult();
}

final class FoundOnThisPc extends ThisPcResult {
  const FoundOnThisPc(this.aired);
  final ThisPcAired aired;
}

final class NotOnThisPc extends ThisPcResult {
  const NotOnThisPc(this.message, {required this.settingsFound});

  /// What to show, in plain words.
  final String message;

  /// Aired is installed here but not ready (starting, being set up): try again later.
  final bool settingsFound;
}

/// Finds Aired on the station PC by itself, so nobody copies a key by hand (contract 3.2,
/// Plan 4 Task 0.3). Read again before each new connection: after a restart the port or
/// the key may have changed.
///
/// 1. The settings file: `AIRED_SETTINGS` if set; else `%ProgramData%\Aired\aired.json`
///    (Windows), `/Library/Application Support/Aired/aired.json` (Mac),
///    `/etc/aired/aired.json` (Linux).
/// 2. From it: `runtime_dir`, `keys_dir`, `api.listen`, `api.port`.
/// 3. The port: `<runtime_dir>/api-port`. The key: `<keys_dir>/operator.key`, or
///    `<runtime_dir>/api-token` when there is no `keys_dir`.
class ThisPcFinder {
  ThisPcFinder({
    required this.os,
    required this.environment,
    required this.readFile,
  });

  /// The real PC's files and environment. In the browser build there are none: it finds
  /// nothing (the browser gets its key from `/app/#key=`).
  factory ThisPcFinder.platform() => ThisPcFinder(
        os: platform.hostOs(),
        environment: platform.environment(),
        readFile: platform.readTextFile,
      );

  final HostOs os;
  final Map<String, String> environment;

  /// The file's text, or null when it cannot be read.
  final Future<String?> Function(String path) readFile;

  String get _sep => os == HostOs.windows ? r'\' : '/';

  /// Where the settings file is looked for; null where Aired does not run.
  String? get settingsPath {
    final set = environment['AIRED_SETTINGS'];
    if (set != null && set.isNotEmpty) return set;
    return switch (os) {
      HostOs.windows =>
        '${environment['ProgramData'] ?? environment['PROGRAMDATA'] ?? r'C:\ProgramData'}'
            r'\Aired\aired.json',
      HostOs.macos => '/Library/Application Support/Aired/aired.json',
      HostOs.linux => '/etc/aired/aired.json',
      HostOs.other => null,
    };
  }

  Future<ThisPcResult> find() async {
    final path = settingsPath;
    if (path == null) {
      return const NotOnThisPc(Words.noAiredOnThisPc, settingsFound: false);
    }
    final text = await readFile(path);
    if (text == null) return const NotOnThisPc(Words.noAiredOnThisPc, settingsFound: false);

    final String runtimeDir;
    final String? keysDir;
    final String listen;
    final int settingsPort;
    try {
      final f = JsonFields.of(jsonDecode(text), 'settings');
      final base = _folderOf(path);
      runtimeDir = _resolve(base, f.str('runtime_dir'));
      final keys = f.strOrNull('keys_dir');
      keysDir = keys == null ? null : _resolve(base, keys);
      final api = f.objOrNull('api');
      listen = api?.strOrNull('listen') ?? '127.0.0.1';
      settingsPort = api?.intOrNull('port') ?? AiredAddress.defaultPort;
    } on ModelError {
      return NotOnThisPc(Words.airedSettingsUnreadable(path), settingsFound: true);
    } on FormatException {
      return NotOnThisPc(Words.airedSettingsUnreadable(path), settingsFound: true);
    }

    final portText = await readFile('$runtimeDir${_sep}api-port');
    final port = int.tryParse(portText?.trim() ?? '') ?? settingsPort;
    if (port < 1 || port > 65535) {
      // Port 0 means "any free port", and the one taken is not written yet.
      return const NotOnThisPc(Words.airedKeyMissing, settingsFound: true);
    }

    final keyPath =
        keysDir == null ? '$runtimeDir${_sep}api-token' : '$keysDir${_sep}operator.key';
    final key = (await readFile(keyPath))?.trim();
    if (key == null || !RegExp(r'^[0-9a-fA-F]{64}$').hasMatch(key)) {
      return const NotOnThisPc(Words.airedKeyMissing, settingsFound: true);
    }

    // Listening on every address: this PC reaches it on its own loopback address.
    final host = switch (listen) {
      '0.0.0.0' || '' => '127.0.0.1',
      '::' || '[::]' => '::1',
      _ => listen.startsWith('[') ? listen.substring(1, listen.length - 1) : listen,
    };
    return FoundOnThisPc(ThisPcAired(AiredAddress(host, port: port), key));
  }

  /// A [KeySource] that reads the key again before each request (contract 3.2, step 4).
  KeySource keySource() => () async {
        final ThisPcResult r;
        try {
          r = await find();
        } on Object {
          // A file that could not be read (in use, no permission): no key this time.
          throw const KeyUnavailable(Words.airedKeyMissing);
        }
        return switch (r) {
          FoundOnThisPc(:final aired) => aired.key,
          NotOnThisPc(:final message) => throw KeyUnavailable(message),
        };
      };

  String _folderOf(String file) {
    final i = file.lastIndexOf(os == HostOs.windows ? RegExp(r'[\\/]') : RegExp('/'));
    return i <= 0 ? (i == 0 ? _sep : '.') : file.substring(0, i);
  }

  /// Aired resolves relative folders in its settings against the settings file's folder.
  String _resolve(String base, String p) {
    if (os == HostOs.windows) {
      if (RegExp(r'^([A-Za-z]:[\\/]|\\\\)').hasMatch(p)) return p;
      // `\foo`: from the root of the settings file's drive, as Rust's `join` does (review M11).
      if (p.startsWith(r'\') || p.startsWith('/')) {
        final drive = RegExp('^[A-Za-z]:').firstMatch(base)?.group(0) ?? '';
        return '$drive$p';
      }
      return '$base$_sep$p';
    }
    return p.startsWith('/') ? p : '$base$_sep$p';
  }
}
