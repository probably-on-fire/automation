import 'dart:async';

/// The device's steady stopwatch clock: it never jumps when the wall clock is changed.
/// Every age and timeout in the core is measured with it (contract 8.1), and tests inject a
/// fake one so they need no real time.
abstract interface class MonotonicClock {
  /// Time since some fixed moment (only differences mean anything).
  Duration get elapsed;
}

class StopwatchClock implements MonotonicClock {
  StopwatchClock() : _watch = Stopwatch()..start();
  final Stopwatch _watch;

  @override
  Duration get elapsed => _watch.elapsed;
}

/// Cancels something a [Scheduler] was asked to run.
typedef CancelScheduled = void Function();

/// Runs code later. Injected so the reconnect backoff and the ticking of the staleness
/// state can be driven by a fake clock in tests.
abstract interface class Scheduler {
  CancelScheduled after(Duration delay, void Function() run);
  CancelScheduled every(Duration period, void Function() run);
}

class TimerScheduler implements Scheduler {
  const TimerScheduler();

  @override
  CancelScheduled after(Duration delay, void Function() run) => Timer(delay, run).cancel;

  @override
  CancelScheduled every(Duration period, void Function() run) =>
      Timer.periodic(period, (_) => run()).cancel;
}
