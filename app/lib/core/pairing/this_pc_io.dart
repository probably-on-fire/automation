import 'dart:io';

import 'this_pc.dart';

HostOs hostOs() {
  if (Platform.isWindows) return HostOs.windows;
  if (Platform.isMacOS) return HostOs.macos;
  if (Platform.isLinux) return HostOs.linux;
  return HostOs.other;
}

Map<String, String> environment() => Platform.environment;

Future<String?> readTextFile(String path) async {
  try {
    return await File(path).readAsString();
  } on FileSystemException {
    return null;
  } on FormatException {
    return null;
  }
}
