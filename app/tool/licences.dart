// Writes LICENCES-third-party.md: every package in pubspec.lock (direct and everything it
// pulls in) with the licence read from that package's own licence file.
//
// Run from aired/app after `flutter pub get`:
//
//     dart run tool/licences.dart
//
// It reads pubspec.lock (which packages, which versions) and .dart_tool/package_config.json
// (where each package is on this machine: the pub cache or the Flutter SDK). It exits with
// status 1, and writes the list anyway, when any licence is not on the accepted list, so a
// later track that adds a package sees it at once.
//
// Uses only dart:io and dart:convert, so it needs no package of its own.

import 'dart:convert';
import 'dart:io';

/// Licences the owner accepted (aired team rules). Anything else stops the build of the list.
const Set<String> accepted = {
  'MIT',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'Apache-2.0',
  'ISC',
  'Zlib',
  'MPL-2.0',
  'Unicode',
  'Public domain',
  'Flutter SDK',
};

class LockedPackage {
  LockedPackage(this.name, this.dependency, this.source, this.version);
  final String name;
  final String dependency;
  final String source;
  final String version;
}

/// pubspec.lock is YAML in a fixed shape that pub writes; reading the four fields we need by
/// line keeps this script free of a YAML package.
List<LockedPackage> readLock(String text) {
  final out = <LockedPackage>[];
  String? name;
  String? dependency;
  String? source;
  var inPackages = false;
  for (final line in const LineSplitter().convert(text)) {
    if (line == 'packages:') {
      inPackages = true;
      continue;
    }
    if (!inPackages) continue;
    if (line.isNotEmpty && !line.startsWith(' ')) break; // the `sdks:` section
    final header = RegExp(r'^  ([A-Za-z0-9_]+):$').firstMatch(line);
    if (header != null) {
      name = header.group(1);
      dependency = null;
      source = null;
      continue;
    }
    final field = RegExp(r'^    (dependency|source|version): "?([^"]*)"?$').firstMatch(line);
    if (field == null || name == null) continue;
    switch (field.group(1)) {
      case 'dependency':
        dependency = field.group(2);
      case 'source':
        source = field.group(2);
      case 'version':
        out.add(LockedPackage(name, dependency ?? '?', source ?? '?', field.group(2)!));
    }
  }
  return out;
}

Map<String, Directory> readPackageRoots(File config) {
  final json = jsonDecode(config.readAsStringSync()) as Map<String, Object?>;
  final packages = json['packages']! as List<Object?>;
  final roots = <String, Directory>{};
  for (final p in packages.cast<Map<String, Object?>>()) {
    var uri = Uri.parse(p['rootUri']! as String);
    if (!uri.isAbsolute) uri = config.uri.resolveUri(uri);
    roots[p['name']! as String] = Directory.fromUri(uri);
  }
  return roots;
}

const List<String> licenceFileNames = [
  'LICENSE',
  'LICENSE.md',
  'LICENSE.txt',
  'LICENCE',
  'LICENCE.md',
  'COPYING',
];

/// The package's own licence file; for an SDK package without one, the nearest one above it
/// (the Flutter SDK's own LICENSE).
File? findLicence(Directory root, {required bool searchUp}) {
  Directory? dir = root;
  for (var depth = 0; dir != null && depth < 4; depth++) {
    for (final name in licenceFileNames) {
      final f = File('${dir.path}${Platform.pathSeparator}$name');
      if (f.existsSync()) return f;
    }
    if (!searchUp) return null;
    final parent = dir.parent;
    dir = parent.path == dir.path ? null : parent;
  }
  return null;
}

String classify(String text, {required String package, required String source}) {
  final t = text.replaceAll(RegExp(r'\s+'), ' ');
  // The Flutter engine's sky_engine LICENSE is the notice file for everything the engine
  // bundles (Skia, ICU, …), each under its own permissive licence. It is the SDK's licence.
  if (source == 'sdk' && package == 'sky_engine') {
    return t.contains('GNU General Public License') || t.contains('GNU Lesser General Public')
        ? 'GPL/LGPL'
        : 'Flutter SDK';
  }
  if (t.contains('GNU GENERAL PUBLIC LICENSE') ||
      t.contains('GNU LESSER GENERAL PUBLIC') ||
      t.contains('GNU Library General Public')) {
    return 'GPL/LGPL';
  }
  if (t.contains('Apache License') && t.contains('Version 2.0')) return 'Apache-2.0';
  if (t.contains('Permission is hereby granted, free of charge')) return 'MIT';
  if (t.contains('Redistribution and use in source and binary forms')) {
    return (t.contains('Neither the name') || t.contains('endorse or promote'))
        ? 'BSD-3-Clause'
        : 'BSD-2-Clause';
  }
  if (t.contains('Mozilla Public License')) return 'MPL-2.0';
  if (t.contains('Permission to use, copy, modify, and/or distribute')) return 'ISC';
  return 'unknown';
}

void main() {
  final lockFile = File('pubspec.lock');
  final configFile = File('.dart_tool/package_config.json');
  if (!lockFile.existsSync() || !configFile.existsSync()) {
    stderr.writeln('Run this from aired/app after `flutter pub get`.');
    exit(2);
  }
  final locked = readLock(lockFile.readAsStringSync())
    ..sort((a, b) => a.name.compareTo(b.name));
  final roots = readPackageRoots(configFile);

  final rows = <String>[];
  final problems = <String>[];
  for (final p in locked) {
    final root = roots[p.name];
    final licenceFile =
        root == null ? null : findLicence(root, searchUp: p.source == 'sdk');
    final licence = licenceFile == null
        ? 'unknown'
        : classify(licenceFile.readAsStringSync(), package: p.name, source: p.source);
    final shown = licence == 'Flutter SDK' ? 'BSD-3-Clause (Flutter SDK)' : licence;
    final where = licenceFile == null
        ? '(no licence file found)'
        : licenceFile.path
            .replaceFirst(Platform.environment['HOME'] ?? '\u0000', '~');
    final version = p.source == 'sdk' ? 'SDK' : p.version;
    rows.add('| ${p.name} | $version | ${p.dependency} | ${p.source} | $shown | `$where` |');
    if (!accepted.contains(licence)) problems.add('${p.name} ${p.version}: $licence');
  }

  final b = StringBuffer()
    ..writeln('# Third-party packages in the Aired app, and their licences')
    ..writeln()
    ..writeln('Written by `dart run tool/licences.dart` from `pubspec.lock` and each '
        "package's own licence file on the machine that ran it. Do not edit by hand: "
        'run the script again after any change to `pubspec.yaml`.')
    ..writeln()
    ..writeln('Accepted licences: ${accepted.where((l) => l != 'Flutter SDK').join(', ')}. '
        'Flutter SDK packages are under the SDK\'s BSD-3-Clause licence '
        '(the engine\'s bundled parts are listed in `sky_engine/LICENSE`).')
    ..writeln()
    ..writeln('${locked.length} packages.')
    ..writeln()
    ..writeln('| Package | Version | Dependency | Source | Licence | Licence file read |')
    ..writeln('|---|---|---|---|---|---|');
  rows.forEach(b.writeln);
  if (problems.isNotEmpty) {
    b
      ..writeln()
      ..writeln('## Not on the accepted list: stop and ask the owner')
      ..writeln();
    for (final p in problems) {
      b.writeln('- $p');
    }
  }
  File('LICENCES-third-party.md').writeAsStringSync(b.toString());
  stdout.writeln('Wrote LICENCES-third-party.md: ${locked.length} packages, '
      '${problems.length} not on the accepted list.');
  for (final p in problems) {
    stdout.writeln('  NOT ACCEPTED: $p');
  }
  if (problems.isNotEmpty) exit(1);
}
