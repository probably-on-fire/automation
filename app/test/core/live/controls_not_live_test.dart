// Every row of design table 9.2 ("When the display is stale or the connection is lost") and
// contract 8.4: one rule, decided in one place.

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/commands/press_rules.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

const List<Freshness> notLiveLevels = [
  Freshness.notLive,
  Freshness.longGone,
  Freshness.starting,
];

void main() {
  group('Skip this, Play now, Publish, Reload (and LIVE: live on, Start break, allow a phone)',
      () {
    const controls = [
      AiredControl.skip,
      AiredControl.playNow,
      AiredControl.publish,
      AiredControl.reload,
      AiredControl.liveOn,
      AiredControl.startBreak,
      AiredControl.allowPhone,
    ];
    test('on while live or slow', () {
      for (final c in controls) {
        for (final l in [Freshness.live, Freshness.slow]) {
          expect(controlState(c, l).enabled, isTrue, reason: '${c.name} $l');
          expect(controlState(c, l).line, isNull);
        }
      }
    });
    test('off while not live, with the line saying why', () {
      for (final c in controls) {
        for (final l in notLiveLevels) {
          final s = controlState(c, l);
          expect(s.enabled, isFalse, reason: '${c.name} $l');
          expect(s.line, 'Not connected: these are off until the live display is back.');
        }
      }
    });
  });

  test('Stop: on, and its sentence adds that the display is not live', () {
    for (final l in notLiveLevels) {
      final s = controlState(AiredControl.stop, l);
      expect(s.enabled, isTrue);
      expect(s.line, 'The display is not live. Aired will still be asked to stop the station.');
    }
  });

  test('Back to log, Let Aired take over: on, with a line that says what they ask for '
      '(never "stop the station")', () {
    for (final c in [AiredControl.backToLog, AiredControl.letAiredTakeOver]) {
      for (final l in notLiveLevels) {
        expect(controlState(c, l).enabled, isTrue);
        expect(controlState(c, l).line,
            'The display is not live. Aired will still be asked to go back to the log.');
      }
    }
  });

  test('End remote: on, with its own line', () {
    for (final l in notLiveLevels) {
      expect(controlState(AiredControl.endRemote, l).enabled, isTrue);
      expect(controlState(AiredControl.endRemote, l).line, Words.endRemoteNotLive);
    }
  });

  test('Phone: Mute is on (it acts on the phone itself), even signed out', () {
    for (final l in Freshness.values) {
      expect(controlState(AiredControl.phoneMute, l).enabled, isTrue, reason: '$l');
    }
  });

  test('Phone: Start break is off', () {
    for (final l in notLiveLevels) {
      expect(controlState(AiredControl.startBreak, l).enabled, isFalse);
    }
  });

  test('Phone: Back to the station (End remote) is on', () {
    for (final l in notLiveLevels) {
      expect(controlState(AiredControl.endRemote, l).enabled, isTrue);
    }
  });

  test("Assistant's request: Allow is off, No stays on (contract 8.4)", () {
    for (final l in notLiveLevels) {
      expect(controlState(AiredControl.allowAssistant, l).enabled, isFalse);
      expect(controlState(AiredControl.declineAssistant, l).enabled, isTrue);
    }
  });

  test('Looking (log, what aired, alarms): readable, greyed, headed "as of <time>"', () {
    for (final l in [Freshness.notLive, Freshness.longGone]) {
      final r = DisplayRules.of(l);
      expect(r.greyed, isTrue);
      expect(r.showAsOf, isTrue);
      expect(r.fullScreenSignedOut, isFalse);
    }
    expect(Words.asOf('3:13:52 pm'), 'as of 3:13:52 pm');
  });

  group('a question left open follows the display', () {
    test('"Skip?" becomes "Not sent: the display is not live."', () {
      final q = OpenQuestion(AiredControl.skip)..follow(Freshness.live);
      expect(q.mayConfirm, isTrue);
      q.follow(Freshness.notLive);
      expect(q.mayConfirm, isFalse);
      expect(q.line, 'Not sent: the display is not live.');
    });

    test('and stays void when the display comes back: the person presses again', () {
      final q = OpenQuestion(AiredControl.skip)
        ..follow(Freshness.notLive)
        ..follow(Freshness.live);
      expect(q.mayConfirm, isFalse);
    });

    test('a question about a safe control is not voided', () {
      final q = OpenQuestion(AiredControl.stop)..follow(Freshness.notLive);
      expect(q.mayConfirm, isTrue);
    });
  });
}
