/// The app's version, as `pubspec.yaml` says it (a test keeps the two the same).
///
/// A build can stamp more on it with `--dart-define=AIRED_BUILD=<text>`, for example the
/// commit it was built from.
const String appVersion = '0.1.0+1';

/// Extra build text from `--dart-define=AIRED_BUILD=…`, or empty.
const String buildStamp = String.fromEnvironment('AIRED_BUILD');

/// What the app shows as its version: `0.1.0+1`, or `0.1.0+1 (abc1234)` with a build stamp.
String get versionText => buildStamp.isEmpty ? appVersion : '$appVersion ($buildStamp)';
