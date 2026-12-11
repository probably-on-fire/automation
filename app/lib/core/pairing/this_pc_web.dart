import 'this_pc.dart';

/// A browser cannot read files: the browser build gets its key from `/app/#key=` instead.
HostOs hostOs() => HostOs.other;

Map<String, String> environment() => const {};

Future<String?> readTextFile(String path) async => null;
