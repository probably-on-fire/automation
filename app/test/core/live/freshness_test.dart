// Every row of design table 11.4 ("What the app shows at each level of staleness") and
// contract 8.1 to 8.5, on an injected clock: no real time passes.

import 'package:aired_app/core/live/freshness.dart';
import 'package:aired_app/core/live/screen_rules.dart';
import 'package:aired_app/core/models/status.dart';
import 'package:aired_app/words/words.dart';
import 'package:flutter_test/flutter_test.dart';

import '../fakes.dart';

StationStatus status({int ageMs = 0, String time = '2026-12-11T20:14:07.25Z'}) =>
    StationStatus.fromJson(statusWith('status.on-air', {'age_ms': ageMs, 'time': time}));

final StationStatus startingMessage = StationStatus.fromJson(example('ws.status.starting')['message']);

const Duration t0 = Duration(seconds: 100);
Duration ms(int v) => t0 + Duration(milliseconds: v);

void main() {
  late FreshnessTracker f;

  setUp(() {
    f = FreshnessTracker(createdAt: t0)..opened(t0);
  });

  group('Live: under 1.5 s', () {
    test('a fresh status is live', () {
      f.message(status(ageMs: 40), ms(0));
      expect(f.read(ms(0)).level, Freshness.live);
      expect(f.read(ms(1459)).level, Freshness.live);
    });

    test('age counts what Aired stamped plus the time since it arrived', () {
      f.message(status(ageMs: 1000), ms(0));
      expect(f.read(ms(499)).ageMs, 1499);
      expect(f.read(ms(499)).level, Freshness.live);
      expect(f.read(ms(500)).level, Freshness.slow);
    });

    test('everything on; meters move', () {
      final r = DisplayRules.of(Freshness.live);
      expect(r.mark, '● LIVE');
      expect(r.greyed, isFalse);
      expect(r.metersSaySlow, isFalse);
      expect(r.countdownsRun, isTrue);
      expect(controlState(AiredControl.skip, Freshness.live).enabled, isTrue);
    });
  });

  group('Slow: 1.5 to 3 s', () {
    test('from 1.5 s to 3 s the picture is slow and still treated as live', () {
      f.message(status(ageMs: 0), ms(0));
      expect(f.read(ms(1500)).level, Freshness.slow);
      expect(f.read(ms(2999)).level, Freshness.slow);
      expect(f.read(ms(2999)).level.isLive, isTrue);
    });

    test('meters fade to their last value and say (slow); controls on', () {
      final r = DisplayRules.of(Freshness.slow);
      expect(r.mark, '◐ SLOW');
      expect(r.metersSaySlow, isTrue);
      expect(r.greyed, isFalse);
      expect(controlState(AiredControl.skip, Freshness.slow).enabled, isTrue);
      expect(Words.slowMeters, '(slow)');
    });
  });

  group('Not live: over 3 s, or no connection', () {
    test('over 3 s old', () {
      f.message(status(ageMs: 0), ms(0));
      expect(f.read(ms(3000)).level, Freshness.slow, reason: '3 s is the last slow moment');
      expect(f.read(ms(3001)).level, Freshness.notLive);
      expect(f.read(ms(3001)).reason, NotLiveReason.notSending);
    });

    test('a message Aired says was already over 3 s old', () {
      f.message(status(ageMs: 0), ms(0));
      f.message(status(ageMs: 3001), ms(100));
      expect(f.read(ms(100)).level, Freshness.notLive);
    });

    test('a message sent at exactly 3000 ms old is slow; at 3001 ms it is not live', () {
      f.message(status(ageMs: 3000), ms(0));
      expect(f.read(ms(0)).level, Freshness.slow);
      f.message(status(ageMs: 3001), ms(1));
      expect(f.read(ms(1)).level, Freshness.notLive);
    });

    test('no connection', () {
      f.message(status(ageMs: 0), ms(0));
      f.disconnected(ms(200), NotLiveReason.cannotReach);
      final r = f.read(ms(200));
      expect(r.level, Freshness.notLive);
      expect(r.reason, NotLiveReason.cannotReach);
    });

    test('greyed, headed "as of <time>", countdowns stopped, amber band', () {
      f.message(status(ageMs: 0, time: '2026-12-11T20:14:07.25Z'), ms(0));
      final reading = f.read(ms(5000));
      expect(reading.asOf!.text, '2026-12-11T20:14:07.25Z');
      final r = DisplayRules.of(Freshness.notLive);
      expect(r.mark, '○ NOT LIVE');
      expect(r.amberBand, isTrue);
      expect(r.greyed, isTrue);
      expect(r.showAsOf, isTrue);
      expect(r.countdownsRun, isFalse);
      expect(r.movingThingsRemoved, isFalse);
      expect(r.bandSentence, 'Losing this screen does not stop the station.');
    });

    test('on-air controls off; Stop and Back to log on, with the warning line', () {
      expect(controlState(AiredControl.skip, Freshness.notLive).enabled, isFalse);
      expect(controlState(AiredControl.stop, Freshness.notLive).enabled, isTrue);
      expect(controlState(AiredControl.stop, Freshness.notLive).line,
          'The display is not live. Aired will still be asked to stop the station.');
      expect(controlState(AiredControl.backToLog, Freshness.notLive).line,
          'The display is not live. Aired will still be asked to go back to the log.');
    });

    test('controls come back by themselves when a live status arrives', () {
      f.message(status(ageMs: 0), ms(0));
      expect(f.read(ms(4000)).level, Freshness.notLive);
      expect(controlState(AiredControl.skip, f.read(ms(4000)).level).enabled, isFalse);
      f.message(status(ageMs: 30), ms(4000));
      expect(controlState(AiredControl.skip, f.read(ms(4000)).level).enabled, isTrue);
      expect(f.read(ms(4000)).level, Freshness.live);
    });
  });

  group('Long gone: not live for over 60 s', () {
    test('60 s after the picture went stale', () {
      f.message(status(ageMs: 0), ms(0));
      // Not live after 3 s; long gone 60 s after that.
      expect(f.read(ms(63000)).level, Freshness.notLive);
      expect(f.read(ms(63001)).level, Freshness.longGone);
      expect(f.read(ms(63001)).notLiveFor, const Duration(milliseconds: 60001));
    });

    test('60 s after the connection dropped, across reconnecting that brings no status', () {
      f.message(status(ageMs: 0), ms(0));
      f.disconnected(ms(1000), NotLiveReason.cannotReach);
      f.opened(ms(30000));
      expect(f.read(ms(30000)).level, Freshness.notLive,
          reason: 'reconnected but nothing heard: still not live, not "starting"');
      expect(f.read(ms(61001)).level, Freshness.longGone);
      expect(f.read(ms(61001)).reason, NotLiveReason.notSending);
    });

    test('a screen that was never live is long gone 60 s after it opened', () {
      final g = FreshnessTracker(createdAt: t0);
      g.disconnected(ms(0), NotLiveReason.cannotReach);
      expect(g.read(ms(60000)).level, Freshness.notLive);
      expect(g.read(ms(60001)).level, Freshness.longGone);
    });

    test('moving things are removed, the band says why and offers Try now', () {
      final r = DisplayRules.of(Freshness.longGone);
      expect(r.movingThingsRemoved, isTrue);
      expect(r.showReason, isTrue);
      expect(r.offerTryNow, isTrue);
      expect(r.mark, '○ NOT LIVE');
      expect(r.bandSentence, Words.losingThisScreen);
    });

    test('the band names the first true reason (contract 8.5)', () {
      f.message(status(ageMs: 0), ms(0));
      f.disconnected(ms(10), NotLiveReason.cannotReach);
      f.deviceHasNetwork = false;
      expect(f.read(ms(70000)).reason, NotLiveReason.noNetwork);
      f.deviceHasNetwork = true;
      expect(f.read(ms(70000)).reason, NotLiveReason.cannotReach);
      expect(reasonSentence(NotLiveReason.noNetwork, address: 'x'), 'This device has no network');
      expect(reasonSentence(NotLiveReason.cannotReach, address: '192.168.1.5'),
          "Can't reach the station PC at 192.168.1.5");
      expect(reasonSentence(NotLiveReason.relayNotConnected, address: '', relaySince: '2:58 pm'),
          'The station PC is not connected to aired.com (since 2:58 pm)');
      expect(reasonSentence(NotLiveReason.notSending, address: ''),
          'Aired is not sending live status');
      expect(Words.onStationPc('http://127.0.0.1:8787/'),
          'If you can hear the station, it is still playing. Open the safe board: '
          'http://127.0.0.1:8787/');
    });
  });

  group('Starting: connected, no status yet', () {
    test('just connected, nothing heard yet', () {
      expect(f.read(t0).level, Freshness.starting);
    });

    test("Aired's own starting message", () {
      f.message(startingMessage, ms(0));
      expect(f.read(ms(2000)).level, Freshness.starting);
    });

    test('starting messages that stop coming become not live', () {
      f.message(startingMessage, ms(0));
      expect(f.read(ms(3001)).level, Freshness.notLive);
    });

    test('amber band "Aired is starting…"; on-air controls off', () {
      final r = DisplayRules.of(Freshness.starting);
      expect(r.amberBand, isTrue);
      expect(r.bandSentence, 'Aired is starting…');
      expect(controlState(AiredControl.skip, Freshness.starting).enabled, isFalse);
      expect(controlState(AiredControl.stop, Freshness.starting).enabled, isTrue);
    });

    test('a status after starting is live', () {
      f.message(startingMessage, ms(0));
      f.message(status(ageMs: 10), ms(250));
      expect(f.read(ms(250)).level, Freshness.live);
    });
  });

  group('Signed out: the token was refused', () {
    test('full screen, no controls', () {
      f.message(status(ageMs: 0), ms(0));
      f.signedOut();
      expect(f.read(ms(10)).level, Freshness.signedOut);
      final r = DisplayRules.of(Freshness.signedOut);
      expect(r.fullScreenSignedOut, isTrue);
      for (final c in AiredControl.values.where((c) => c != AiredControl.phoneMute)) {
        expect(controlState(c, Freshness.signedOut).enabled, isFalse, reason: c.name);
      }
      expect(Words.signedOut('WXYZ-FM'), 'This screen is no longer paired with WXYZ-FM.');
    });

    test('pairing again starts afresh', () {
      f.signedOut();
      f.pairedAgain();
      f.message(status(ageMs: 0), ms(0));
      expect(f.read(ms(0)).level, Freshness.live);
    });
  });

  test("the device's wall clock is never used: a status whose time is years off is live", () {
    f.message(status(ageMs: 20, time: '1999-01-01T00:00:00Z'), ms(0));
    expect(f.read(ms(100)).level, Freshness.live);
  });
}
