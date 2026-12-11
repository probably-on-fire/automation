// Holds (design 9.1, 9.3; A2 review I4, I5): while any other pointer is down, no hold
// starts and none completes; only when every pointer is up can a clean hold begin. A hold
// is abandoned when the app or window loses focus.

import 'package:aired_app/core/commands/press_rules.dart';
import 'package:flutter_test/flutter_test.dart';

import '../fakes.dart';

void main() {
  late FakeClock clock;
  late HoldToConfirm hold;
  setUp(() {
    clock = FakeClock();
    hold = HoldToConfirm(clock);
  });

  test('finger A, palm B, A lifts, finger C: no hold while B rests (the third pointer)', () {
    hold
      ..pointerDown(1)
      ..pointerDown(2)
      ..pointerUp(1)
      ..pointerDown(3);
    expect(hold.holding, isFalse);
    clock.advanceMs(2000);
    expect(hold.tick(), isFalse);
    expect(hold.pointerUp(3), isFalse);
  });

  test('a finger down while another pointer is down never starts a hold, in any order', () {
    hold
      ..pointerDown(1)
      ..pointerDown(2)
      ..pointerUp(2); // the palm lifts, but A was spoiled with it
    clock.advanceMs(1500);
    expect(hold.tick(), isFalse);
    expect(hold.pointerUp(1), isFalse);
  });

  test('a cancelled palm still counts as up only when it is cancelled', () {
    hold
      ..pointerDown(1)
      ..pointerDown(2)
      ..pointerCancel(1)
      ..pointerDown(3);
    clock.advanceMs(1500);
    expect(hold.tick(), isFalse);
    hold
      ..pointerCancel(2)
      ..pointerUp(3)
      ..pointerDown(4);
    clock.advanceMs(1000);
    expect(hold.tick(), isTrue, reason: 'every pointer was up: a clean hold');
  });

  test('losing focus abandons the hold until every pointer is up', () {
    hold.pointerDown(1);
    clock.advanceMs(500);
    hold.abandon();
    clock.advanceMs(1000);
    expect(hold.tick(), isFalse);
    expect(hold.pointerUp(1), isFalse);
    hold.pointerDown(2);
    clock.advanceMs(1000);
    expect(hold.tick(), isTrue);
  });
}
