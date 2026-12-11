import '../models/me.dart';

/// Which contract an Aired was built to, found by the steps of contract section 4.
enum AiredGeneration {
  /// Answers `GET /api/v1/me`: uses its capabilities.
  contract2,

  /// No `/me`, but `GET /api/v1/system` answers: Plan 4's Aired.
  plan4,

  /// Neither: Aired as built before Plan 4. The BUILT routes only.
  asBuilt,
}

/// What this Aired can do, for this key. A control whose capability is not listed is
/// hidden, and nothing it needs is ever sent (contract 4, "A client must", rule 4).
class AiredAbilities {
  const AiredAbilities({
    required this.generation,
    required this.capabilities,
    this.me,
  });

  /// The capabilities a Plan 4 Aired is taken to have (contract 4, step 2).
  static const Set<String> plan4Capabilities = {
    'alarm_parts',
    'assistant_requests',
    'library',
    'setup',
  };

  /// The contract version this app was written to.
  static const int appContract = 2;

  final AiredGeneration generation;
  final Set<String> capabilities;

  /// The answer of `GET /api/v1/me`, when this Aired has it.
  final Me? me;

  bool has(String capability) => capabilities.contains(capability);

  /// This Aired is newer than this app: carry on by the capabilities the app knows, and say
  /// under Settings → About that the app should be updated.
  bool get newerThanApp => (me?.contract ?? 0) > appContract;

  /// Whether a command may say `"source": "app"` (contract 3.7: only to an Aired that lists
  /// `roles`; an older one would refuse or mislabel it, so then no `source` is sent).
  bool get mayLabelSourceApp => has('roles');

  /// Whether the live status may be asked for `rate=` and `short=` (contract 7.1).
  bool get hasShortEvents => has('events_short');

  /// The rights this key has on [station]. Before contract 2 one key has every right.
  Set<String> rightsOn(String station) {
    final m = me;
    if (m == null) return const {'look', 'air', 'log', 'admin'};
    for (final s in m.stations) {
      if (s.id == station) return s.rights;
    }
    return const {};
  }
}
