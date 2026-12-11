// No screen of the first slice holds a sentence of its own: every one comes from
// lib/words/words.dart, the app core's words, or lib/features/board/board_words.dart.

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

import '../words/words_test.dart' show hardCodedWords;

/// The one file under lib/features that is itself a word list.
const String wordList = 'lib/features/board/board_words.dart';

void main() {
  test('no screen under lib/features, nor the shell, holds a sentence of its own', () {
    final files = [
      File('lib/app.dart'),
      File('lib/main.dart'),
      ...Directory('lib/features')
          .listSync(recursive: true)
          .whereType<File>()
          .where((f) => f.path.endsWith('.dart')),
    ];
    expect(files.length, greaterThan(8));
    final problems = <String>[];
    for (final f in files) {
      final path = f.path.replaceAll(r'\', '/');
      if (path == wordList) continue;
      for (final (line, literal) in hardCodedWords(f.readAsStringSync())) {
        problems.add('$path:$line  $literal');
      }
    }
    expect(problems, isEmpty,
        reason: 'Move these words to $wordList:\n${problems.join('\n')}');
  });

  test('the word list exists', () {
    expect(File(wordList).existsSync(), isTrue);
  });

  test('no screen of the slice sends a command except through the board controller', () {
    // The command sender is reached from one place only; the screens never touch the
    // HTTP client's command route.
    final problems = <String>[];
    for (final f in Directory('lib/features')
        .listSync(recursive: true)
        .whereType<File>()
        .where((f) => f.path.endsWith('.dart'))) {
      final text = f.readAsStringSync();
      if (text.contains('postCommand')) problems.add('${f.path}: postCommand');
      if (!f.path.endsWith('board_controller.dart') &&
          RegExp(r'sender\.(send|press|tryAgain|confirmRepeat)\(').hasMatch(text)) {
        problems.add('${f.path}: uses the sender directly');
      }
    }
    expect(File('lib/app.dart').readAsStringSync().contains('postCommand'), isFalse);
    expect(problems, isEmpty);
  });
}
