import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'app.dart';
import 'core/pairing/browser_key.dart';
import 'core/providers.dart';

void main() {
  // First, before anything can show or keep the address: take the browser build's key out
  // of the address bar and history (contract 3.2).
  final browserKey = takeBrowserKey();
  runApp(
    ProviderScope(
      overrides: [browserKeyProvider.overrideWithValue(browserKey)],
      child: const AiredApp(),
    ),
  );
}
