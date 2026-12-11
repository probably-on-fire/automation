import '../../words/words.dart';
import '../live/screen_rules.dart';
import '../models/status.dart';

/// One command to send (contract 9): its name, its fields, the control it belongs to (for
/// the staleness rule), and the reason.
///
/// The commands that exist today have their own constructors. Every on-air one names the
/// item it means (contract 9.2, 9.3: "An app always names the item"); there is no way here to
/// make a `skip` that names nothing.
class CommandRequest {
  const CommandRequest._({
    required this.command,
    required this.control,
    required this.reason,
    this.who,
    this.fields = const {},
  });

  /// Skip the item on air: only if [onAir] is still the one on air when it lands; otherwise
  /// Aired skips nothing and says so (409).
  factory CommandRequest.skip(StatusItem onAir, {required String reason, String? who}) =>
      CommandRequest._(
        command: 'skip',
        control: AiredControl.skip,
        reason: reason,
        who: who,
        fields: {'item_id': onAir.itemId, 'log_date': onAir.logDate},
      );

  /// Play an item of the part of the log on air that has not started.
  factory CommandRequest.playNow({
    required String itemId,
    required String logDate,
    required String reason,
    String? who,
  }) =>
      CommandRequest._(
        command: 'play_now',
        control: AiredControl.playNow,
        reason: reason,
        who: who,
        fields: {'item_id': itemId, 'log_date': logDate},
      );

  /// Silence until someone presses Back to log.
  factory CommandRequest.stop({required String reason, String? who}) => CommandRequest._(
        command: 'stop',
        control: AiredControl.stop,
        reason: reason,
        who: who,
      );

  /// Back to log.
  factory CommandRequest.resume({required String reason, String? who}) => CommandRequest._(
        command: 'resume',
        control: AiredControl.backToLog,
        reason: reason,
        who: who,
      );

  /// Publish `logs/<date>.json` now; without [date], the station's current log date.
  factory CommandRequest.reloadLog({String? date, required String reason, String? who}) =>
      CommandRequest._(
        command: 'reload_log',
        control: AiredControl.reload,
        reason: reason,
        who: who,
        fields: {'date': ?date},
      );

  /// A command defined elsewhere (Project 6's, contract 9.4), built by the track that owns
  /// it. [fields] are exactly the command's own; the sender adds `reason`, `who`,
  /// `request_id` and `source`.
  factory CommandRequest.other({
    required String command,
    required AiredControl control,
    required String reason,
    String? who,
    Map<String, Object?> fields = const {},
  }) =>
      CommandRequest._(
        command: command,
        control: control,
        reason: reason,
        who: who,
        fields: fields,
      );

  final String command;
  final AiredControl control;

  /// Why, 1 to 200 characters, no control characters. On-air buttons send a fixed, true
  /// sentence ([Words.fixedReason]).
  final String reason;

  /// Who, when the person on the board said ("Who's on the board?").
  final String? who;
  final Map<String, Object?> fields;

  static final RegExp _control = RegExp(r'[\u0000-\u001F\u007F]');

  /// Why this would be refused before it is sent, in plain words; null when it is fine.
  String? get problem {
    if (reason.isEmpty || reason.length > 200 || _control.hasMatch(reason)) {
      return Words.notSentBadValue('the reason');
    }
    final w = who;
    if (w != null && (w.isEmpty || w.length > 200 || _control.hasMatch(w))) {
      return Words.notSentBadValue('the name of who pressed it');
    }
    for (final name in fields.keys) {
      if (reservedFields.contains(name)) return Words.notSentBadValue('the command');
    }
    return null;
  }

  /// Names only the sender writes. A command's own fields may never carry them (review M4).
  static const Set<String> reservedFields = {'command', 'reason', 'who', 'request_id', 'source'};

  /// The body sent to `POST …/commands`. `"source": "app"` only to an Aired that lists
  /// `roles` (contract 3.7); otherwise no `source`.
  Map<String, Object?> body({required String requestId, required bool labelSourceApp}) => {
        // The command's own fields first, so the sender's names always win (review M4).
        for (final e in fields.entries)
          if (!reservedFields.contains(e.key)) e.key: e.value,
        'command': command,
        'reason': reason,
        'who': ?who,
        'request_id': requestId,
        if (labelSourceApp) 'source': 'app',
      };
}
