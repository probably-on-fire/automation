// Test doubles for the app core, usable by every track's tests:
// a clock and scheduler that move only when told, and a live status socket fed by hand.

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:aired_app/core/live/live_socket.dart';
import 'package:aired_app/core/time/clock.dart';

/// A steady clock and a scheduler that run only when [advance] is called.
class FakeClock implements MonotonicClock, Scheduler {
  Duration _now = Duration.zero;
  final List<_Due> _due = [];

  @override
  Duration get elapsed => _now;

  /// Moves time on, running everything that falls due, in order.
  void advance(Duration by) {
    final end = _now + by;
    while (true) {
      _due.sort((a, b) => a.at.compareTo(b.at));
      final next = _due.where((d) => d.at <= end).firstOrNull;
      if (next == null) break;
      _now = next.at;
      if (next.period != null) {
        next.at += next.period!;
      } else {
        _due.remove(next);
      }
      next.run();
    }
    _now = end;
  }

  void advanceMs(int ms) => advance(Duration(milliseconds: ms));

  /// A wall clock that moves with this steady clock, unless the device "sleeps".
  final DateTime _wallStart = DateTime.utc(2026, 12, 11, 12);
  Duration _wallExtra = Duration.zero;
  DateTime wall() => _wallStart.add(_now + _wallExtra);

  /// The device slept for [by]: its wall clock moved on, its steady clock did not (as on
  /// iOS and some Android devices).
  void sleep(Duration by) => _wallExtra += by;

  int get pending => _due.length;

  @override
  CancelScheduled after(Duration delay, void Function() run) {
    final d = _Due(_now + delay, run, null);
    _due.add(d);
    return () => _due.remove(d);
  }

  @override
  CancelScheduled every(Duration period, void Function() run) {
    final d = _Due(_now + period, run, period);
    _due.add(d);
    return () => _due.remove(d);
  }
}

class _Due {
  _Due(this.at, this.run, this.period);
  Duration at;
  final void Function() run;
  final Duration? period;
}

/// A live status socket the test feeds by hand.
class FakeLiveSocket implements LiveSocket {
  final StreamController<String> _in = StreamController();
  bool closed = false;

  @override
  Stream<String> get messages => _in.stream;

  void send(Object? json) => _in.add(jsonEncode(json));
  void sendText(String text) => _in.add(text);

  /// Aired closed the connection.
  Future<void> drop() => _in.close();

  @override
  Future<void> close() async {
    closed = true;
    if (!_in.isClosed) await _in.close();
  }
}

/// Reads one example file of aired/api-examples.
Map<String, Object?> example(String name) =>
    jsonDecode(File('../api-examples/$name.json').readAsStringSync()) as Map<String, Object?>;

/// The response body of an `http` example.
Object? exampleBody(String name) =>
    (example(name)['response']! as Map<String, Object?>)['body'];

/// The status of an `http` example.
int exampleStatus(String name) =>
    (example(name)['response']! as Map<String, Object?>)['status']! as int;

/// A status example's body, with [changes] applied (a copy).
Map<String, Object?> statusWith(String name, [Map<String, Object?> changes = const {}]) {
  final e = example(name);
  final body = (e['response'] ?? {'body': e['message']}) as Map<String, Object?>;
  return {...(body['body']! as Map<String, Object?>), ...changes};
}

/// Lets queued microtasks and stream events run.
Future<void> settle() => Future<void>.delayed(Duration.zero);
