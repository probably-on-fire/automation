import '../api/api_client.dart';
import '../api/api_result.dart';
import '../commands/request_id.dart';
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
  final int version;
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

/// Aired refused it (it would not play, not allowed, …). Nothing was written; the draft is
/// kept.
class NotPublished extends PublishOutcome {
  const NotPublished(super.message, {this.refusal});
  final ApiResult<Object?>? refusal;
}

/// No answer, or Aired failed part way: it may or may not have been published. The draft is
/// kept. Publishing it again is safe, because it carries the same `base_version`: if the
/// first one landed, Aired answers [NewerVersion] and writes nothing.
class PublishUnknown extends PublishOutcome {
  const PublishUnknown(super.message);
}

/// Publishes drafts (design 8.4, step 5): the whole day with the version it was made from.
/// It never sends again by itself.
class DraftPublisher {
  DraftPublisher({
    required this.client,
    required this.labelSourceApp,
    this.store,
    RequestIdMaker? ids,
  }) : _ids = ids ?? RequestIdMaker();

  final AiredApiClient client;
  final bool Function() labelSourceApp;

  /// Where the draft is kept; it is thrown away there once published.
  final DraftStore? store;
  final RequestIdMaker _ids;

  Future<PublishOutcome> publish(LogDraft draft, {required String reason, String? who}) async {
    final result = await client.putLog(draft.station, draft.date, {
      'base_version': draft.baseVersion,
      'reason': reason,
      'who': ?who,
      'request_id': _ids.next(),
      if (labelSourceApp()) 'source': 'app',
      'log': draft.log,
    });
    switch (result) {
      case ApiOk(:final value):
        final version = value['version'];
        if (version is! int) {
          return const PublishUnknown(
              "Aired's answer could not be read, so it may or may not have been published. "
              'Look at Versions.');
        }
        await store?.discard(DraftKey(draft.station, draft.date));
        final detail = value['detail'];
        return Published(detail is String ? detail : 'Published as version $version.',
            version: version);
      case ApiRefused(status: 409, :final body) when body?.code == 'newer_version':
        final current = body!.extra['current'];
        return NewerVersion(body.error,
            current: current is Map<String, Object?> ? current : const {});
      case ApiNoAnswer() || ApiFailed() || ApiUnreadable():
        return PublishUnknown(result.message);
      default:
        return NotPublished(result.message, refusal: result);
    }
  }
}
