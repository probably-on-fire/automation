import 'dart:io';

import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

/// Files under lib/ui that may hold sentences of their own, and why.
const Map<String, String> allowed = {
  'lib/ui/gallery.dart':
      'The debug-only parts gallery: made-up sample data and labels for reviewers.',
};

/// A line may keep a literal with letters in it when it ends with this: the literal is a
/// value read from Aired or a programmer's message, never something a person is shown.
const String notShown = '// not shown';

final RegExp _literal = RegExp(r'''r?'((?:\\.|[^'\\])*)'|r?"((?:\\.|[^"\\])*)"''');
final RegExp _letters = RegExp(r'[A-Za-z]{2,}');

final RegExp _triple = RegExp("r?'''(.*?)'''" r'|r?"""(.*?)"""', dotAll: true);

/// The hard-coded words on the lines of one Dart file: (line number, literal).
List<(int, String)> hardCodedWords(String all) {
  final found = <(int, String)>[];
  // Strings in triple quotes first (they may run over many lines); each is then blanked
  // out, keeping its line breaks, so the line-by-line pass below does not see it.
  final source = all.replaceAllMapped(_triple, (m) {
    final text = m.group(1) ?? m.group(2) ?? '';
    final line = '\n'.allMatches(all.substring(0, m.start)).length + 1;
    final lineText = all.split('\n')[line - 1];
    final commented = lineText.trimLeft().startsWith('//');
    if (!commented && _letters.hasMatch(text)) {
      found.add((line, m.group(0)!.split('\n').first));
    }
    return commented ? m.group(0)! : '\n' * '\n'.allMatches(m.group(0)!).length;
  });
  final lines = source.split('\n');
  var inBlockComment = false;
  for (var i = 0; i < lines.length; i++) {
    var line = lines[i];
    if (inBlockComment) {
      final end = line.indexOf('*/');
      if (end < 0) continue;
      line = line.substring(end + 2);
      inBlockComment = false;
    }
    final trimmed = line.trimLeft();
    if (trimmed.startsWith('//')) continue;
    if (trimmed.startsWith('import ') ||
        trimmed.startsWith('export ') ||
        trimmed.startsWith('part ')) {
      continue;
    }
    if (line.trimRight().endsWith(notShown)) continue;
    for (final m in _literal.allMatches(line)) {
      // What is inside ${...} or after $ is code, not words.
      final text = (m.group(1) ?? m.group(2) ?? '')
          .replaceAll(RegExp(r'\$\{[^}]*\}'), '')
          .replaceAll(RegExp(r'\$[A-Za-z_][A-Za-z0-9_]*'), '')
          .replaceAll(RegExp(r'\\[nrt]'), '');
      if (_letters.hasMatch(text)) found.add((i + 1, m.group(0)!));
    }
    if (line.contains('/*') && !line.contains('*/')) inBlockComment = true;
  }
  return found;
}

void main() {
  group('the scan itself', () {
    test('finds a sentence in a widget', () {
      expect(hardCodedWords("child: Text('Skip this'),"), hasLength(1));
      expect(hardCodedWords('child: Text("Off"),'), hasLength(1));
    });
    test('finds a sentence in triple quotes, on one line or over several', () {
      expect(hardCodedWords("child: Text('''Skip this'''),"), hasLength(1));
      expect(hardCodedWords('child: Text("""Skip this"""),'), hasLength(1));
      final found = hardCodedWords("final a = 1;\nfinal t = '''\nSkip\nthis\n''';\nText('Off');");
      expect(found.map((f) => f.$1), [2, 6]);
    });
    test('passes words from the word list, figures, joins, comments and marked lines', () {
      const ok = '''
import 'package:flutter/widgets.dart';
// A comment with 'words in quotes'.
/// A doc comment saying "hello there".
child: Text(Words.sending),
final a = '\${x.round()}';
final b = '\$name.';
final c = ', ';
final d = '--:--';
case 'green': // not shown
''';
      expect(hardCodedWords(ok), isEmpty);
    });
  });

  test('no widget under lib/ui holds a sentence of its own: all come from lib/words', () {
    final files = Directory('lib/ui')
        .listSync(recursive: true)
        .whereType<File>()
        .where((f) => f.path.endsWith('.dart'))
        .toList();
    expect(files.length, greaterThan(8), reason: 'lib/ui was not found or is empty');
    final problems = <String>[];
    for (final f in files) {
      final path = f.path.replaceAll(r'\', '/');
      if (allowed.containsKey(path)) continue;
      for (final (line, literal) in hardCodedWords(f.readAsStringSync())) {
        problems.add('$path:$line  $literal');
      }
    }
    expect(problems, isEmpty,
        reason: 'Move these words to lib/words/words.dart:\n${problems.join('\n')}');
  });

  test('every file let off the scan still exists', () {
    for (final path in allowed.keys) {
      expect(File(path).existsSync(), isTrue, reason: path);
    }
  });

  group('times and figures', () {
    test('a time of day reads as the studio clock does', () {
      expect(Words.clockTime(DateTime.utc(2026, 12, 11, 15, 14, 7)), '3:14 pm');
      expect(Words.clockTime(DateTime.utc(2026, 12, 11, 15, 14, 7), seconds: true),
          '3:14:07 pm');
      expect(Words.clockTime(DateTime.utc(2026, 12, 11, 0, 5)), '12:05 am');
      expect(Words.clockTime(DateTime.utc(2026, 12, 11, 12, 0)), '12:00 pm');
    });
    test('a length of time as figures', () {
      expect(Words.clockDuration(const Duration(seconds: 7)), '0:07');
      expect(Words.clockDuration(const Duration(minutes: 45, seconds: 53)), '45:53');
      expect(Words.clockDuration(const Duration(hours: 1, minutes: 2, seconds: 3)), '1:02:03');
      expect(Words.clockDuration(Duration.zero), '0:00');
    });
    test('a length of time said aloud', () {
      expect(Words.spokenDuration(const Duration(minutes: 45, seconds: 53)),
          '45 minutes 53 seconds');
      expect(Words.spokenDuration(const Duration(hours: 1, minutes: 1, seconds: 1)),
          '1 hour 1 minute 1 second');
      expect(Words.spokenDuration(Duration.zero), '0 seconds');
      expect(Words.spokenDuration(const Duration(minutes: 2)), '2 minutes');
    });
    test('how long an alarm has been up', () {
      expect(Words.alarmSinceFor('3:12 pm', const Duration(seconds: 20)),
          'since 3:12 pm (under 1 min)');
      expect(Words.alarmSinceFor('3:12 pm', const Duration(minutes: 2, seconds: 5)),
          'since 3:12 pm (2 min)');
      expect(Words.alarmSinceFor('3:12 pm', const Duration(minutes: 135)),
          'since 3:12 pm (2 h 15 min)');
    });
    test('the line for an alarm with no parts names the contact, or nobody in particular', () {
      expect(Words.alarmNoPartsTodo('Pat, 555-0142'),
          'Nothing you need to do unless it stays. If it does, call Pat, 555-0142.');
      expect(Words.alarmNoPartsTodo(null),
          "Nothing you need to do unless it stays. If it does, call whoever looks after your station's computer.");
    });
    test('the hold hint counts seconds', () {
      expect(Words.holdHint(1), 'Hold for 1 second');
      expect(Words.holdHint(2), 'Hold for 2 seconds');
    });
  });
}
