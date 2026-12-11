import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'app.dart';
import 'core/providers.dart';

void main() {
  // First, before anything can show or keep the address: the browser build's key
  // (contract 3.2). `web/flutter_bootstrap.js` has normally already taken it out of the
  // address bar, before this code was even fetched; this takes it over and, if that script
  // did not run, takes it out of the address bar and the history itself.
  final browserKey = takeArrivingKey();
  runApp(
    ProviderScope(
      overrides: [browserKeyProvider.overrideWithValue(browserKey)],
      child: const AiredApp(),
    ),
  );
}
