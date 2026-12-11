import 'dart:convert';

import '../../words/words.dart';
import '../api/api_client.dart';
import '../api/api_result.dart';
import '../commands/command_sender.dart';
import '../commands/request_id.dart';
import '../core_words.dart';
import '../live/freshness.dart';
import '../live/live_connection.dart';
import '../live/screen_rules.dart';
import '../models/audit.dart';
import '../time/clock.dart';
import 'draft_store.dart';
import 'log_draft.dart';

/// What publishing a draft came to (contract 13.4).
sealed class PublishOutcome {
  const PublishOutcome(this.message);

  /// The sentence to show: Aired's own where it gave one.
  final String message;
}

/// Published: the draft was thrown away.
class Published extends PublishOutcome {
  const Published(super.message, {required this.version});
  final int? version;
}

/// Someone else published first (409 `newer_version`). Nothing was written and the draft is
/// kept. This is a stop, never a retry: the person picks **See what changed** or **Apply
/// my changes to the new version** (`LogDraft.rebaseOnto`), then reviews and publishes.
class NewerVersion extends PublishOutcome {
  const NewerVersion(super.message, {required this.current});

  /// `current` as Aired sent it (`version`, `by`, `at`, `reason`).
  final Map<String, Object?> current;

  int? get version => current['version'] is int ? current['version']! as int : null;
}

/// Not sent, or refused (not live, already publishing, would not play, not allowed, …).
/// Nothing was written; the draft is kept.
class NotPublished extends PublishOutcome {
  const NotPublished(super.message, {this.refusal});
  final ApiResult<Object?>? refusal;
}

/// No answer, or Aired failed part way: it may or may not have been published. The draft is
/// kept. Publishing it again unchanged, soon, sends the **same** request id, so Aired
/// answers its first answer if it had published it.
class PublishUnknown extends PublishOutcome {
  const PublishUnknown(super.message);
}

/// Publishes drafts (design 8.4, step 5) by the command rules (contract 8.4, 10; controller
/// ruling R3):
/// - refused, not sent, while the screen is not live (control `publish`);
/// - one at a time: a second tap while one is in flight sends nothing;
/// - after an unknown outcome, the same draft published again within
///   [CommandSender.sameIdWindow] reuses the request id; a changed draft, or later, a new id;
/// - a 409 `newer_version` after an unknown outcome of the person's own is checked against
///   Aired's audit, so their own publish is never reported as someone else's;
/// - the whole day always goes with the version the draft was made from. Never sent again by
///   itself.
class DraftPublisher {
  DraftPublisher({
    required this.client,
    required this.station,
    required this.freshness,
    required this.labelSourceApp,
    this.store,
    RequestIdMaker? ids,
    MonotonicClock? clock,
    WallClock? wallClock,
  })  : _ids = ids ?? RequestIdMaker(),
        _clock = clock ?? StopwatchClock(),
        _wall = wallClock ?? DateTime.now;

  final AiredApiClient client;
  final String station;
  final Freshness Function() freshness;
  final bool Function() labelSourceApp;

  /// Where the draft is kept; it is thrown away there once published.
  final DraftStore? store;
  final RequestIdMaker _ids;
  final MonotonicClock _clock;
  final WallClock _wall;

  bool _inFlight = false;

  /// After an unknown outcome, per draft: the request id, what was sent, and when.
  final Map<DraftKey, _Pending> _pending = {};

  /// A publish is in flight: the Publish button is off.
  bool get publishing => _inFlight;

  Future<PublishOutcome> publish(LogDraft draft, {required String reason, String? who}) async {
    if (_inFlight) return const NotPublished(CoreWords.stillWaiting);
    final level = freshness();
    if (level == Freshness.signedOut) return const NotPublished(Words.notSentSignedOut);
    if (!controlState(AiredControl.publish, level).enabled) {
      return const NotPublished(Words.notSentNotLive);
    }
    final key = DraftKey(draft.station, draft.date);
    final fingerprint = jsonEncode([draft.baseVersion, reason, who, draft.log]);
    final pending = _pending[key];
    final reuse = pending != null &&
        pending.fingerprint == fingerprint &&
        _since(pending.at, pending.wall) < CommandSender.sameIdWindow;
    final requestId = reuse ? pending.requestId : _ids.next();

    _inFlight = true;
    final sentAt = _clock.elapsed;
    final sentWall = _wall();
    final ApiResult<Map<String, Object?>> result;
    try {
      result = await client.putLog(draft.station, draft.date, {
        'base_version': draft.baseVersion,
        'reason': reason,
        'who': ?who,
        'request_id': requestId,
        if (labelSourceApp()) 'source': 'app',
        'log': draft.log,
      });
    } finally {
      _inFlight = false;
    }

    switch (result) {
      case ApiOk(:final value):
        _pending.remove(key);
        await store?.discard(key);
        final version = value['version'];
        final detail = value['detail'];
        return Published(
          detail is String ? detail : CoreWords.publishedAs(version is int ? version : null),
          version: version is int ? version : null,
        );
      case ApiRefused(status: 409, :final body) when body?.code == 'newer_version':
        // Our own earlier publish, whose answer was lost? Aired's audit says.
        final earlier = pending;
        final current = body!.extra['current'];
        if (earlier != null && await _auditShowsDone(earlier.requestId)) {
          _pending.remove(key);
          final v = current is Map<String, Object?> && current['version'] is int
              ? current['version']! as int
              : null;
          if (earlier.fingerprint == fingerprint) {
            // The very same publish, sent again too late for Aired to recognise the id.
            await store?.discard(key);
            return Published(CoreWords.publishedEarlier(v), version: v);
          }
          // The person changed the draft after their own earlier publish went through: the
          // newer version is theirs. Keep the draft, and say so (never "someone else").
          return NewerVersion(CoreWords.newerIsYours(v),
              current: current is Map<String, Object?> ? current : const {});
        }
        _pending.remove(key);
        return NewerVersion(body.error,
            current: current is Map<String, Object?> ? current : const {});
      case ApiNoAnswer() || ApiFailed() || ApiUnreadable():
        // Timed from the send: the id is reused only while Aired surely remembers it.
        _pending[key] = _Pending(requestId, fingerprint, sentAt, sentWall);
        return PublishUnknown(result.message);
      default:
        _pending.remove(key);
        return NotPublished(result.message, refusal: result);
    }
  }

  Future<bool> _auditShowsDone(String requestId) async {
    try {
      final audit = await client.audit(station);
      if (audit is! ApiOk<List<AuditLine>>) return false;
      return audit.value.any((l) => l.requestId == requestId && l.result == 'done');
    } on Object {
      return false;
    }
  }

  Duration _since(Duration steady, DateTime wall) {
    final bySteady = _clock.elapsed - steady;
    final byWall = _wall().difference(wall);
    return byWall > bySteady ? byWall : bySteady;
  }
}

class _Pending {
  _Pending(this.requestId, this.fingerprint, this.at, this.wall);
  final String requestId;
  final String fingerprint;
  final Duration at;
  final DateTime wall;
}
