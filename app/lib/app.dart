import 'package:flutter/widgets.dart';

import 'build_info.dart';
import 'words/words.dart';

/// The app's shell (track APP-A9). For now one placeholder screen: it says what this is and
/// shows the version. Routing per kind of user comes with the first screens.
///
/// Built on Flutter's widgets library only: the Material library now ships as the separate
/// package `material_ui`, which is not on the owner-approved list yet.
class AiredApp extends StatelessWidget {
  const AiredApp({super.key});

  @override
  Widget build(BuildContext context) {
    return WidgetsApp(
      title: Words.appName,
      color: const Color(0xFF1B2430),
      debugShowCheckedModeBanner: false,
      builder: (context, _) => const PlaceholderScreen(),
    );
  }
}

class PlaceholderScreen extends StatelessWidget {
  const PlaceholderScreen({super.key});

  @override
  Widget build(BuildContext context) {
    const text = TextStyle(color: Color(0xFFF2F4F7), fontSize: 20, height: 1.4);
    return ColoredBox(
      color: const Color(0xFF1B2430),
      child: Center(
        child: Padding(
          padding: const EdgeInsets.all(32),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 560),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  Words.placeholderTitle,
                  style: text.copyWith(fontSize: 32, fontWeight: FontWeight.w700),
                ),
                const SizedBox(height: 16),
                const Text(Words.placeholderBody, style: text),
                const SizedBox(height: 24),
                Text(
                  Words.placeholderVersion(versionText),
                  style: text.copyWith(fontSize: 16, color: const Color(0xFFB8C0CC)),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
