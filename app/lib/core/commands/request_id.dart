import 'dart:math';

/// Makes a new `request_id` at the moment of each press (contract 10, rule 1): random, 16
/// characters of `A-Za-z0-9`, within Aired's `^[A-Za-z0-9_+-]{1,64}$`.
class RequestIdMaker {
  RequestIdMaker([Random? random]) : _random = random ?? Random.secure();

  static const String _alphabet =
      'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';
  static const int length = 16;
  static final RegExp pattern = RegExp(r'^[A-Za-z0-9_+-]{1,64}$');

  final Random _random;

  String next() => String.fromCharCodes(
        List.generate(length, (_) => _alphabet.codeUnitAt(_random.nextInt(_alphabet.length))),
      );
}
