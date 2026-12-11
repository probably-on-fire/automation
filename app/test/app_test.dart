import 'dart:io';

import 'package:aired_app/app.dart';
import 'package:aired_app/build_info.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('the placeholder says what this is and shows the version', (tester) async {
    await tester.pumpWidget(const AiredApp());
    expect(find.text(Words.placeholderTitle), findsOneWidget);
    expect(find.text(Words.placeholderBody), findsOneWidget);
    expect(find.text('Version $versionText'), findsOneWidget);
  });

  test('build_info.dart carries the version pubspec.yaml says', () {
    final pubspec = File('pubspec.yaml').readAsStringSync();
    final match = RegExp(r'^version: (\S+)$', multiLine: true).firstMatch(pubspec);
    expect(match, isNotNull);
    expect(appVersion, match!.group(1));
  });
}
