import '../json/json_fields.dart';

/// `GET /api/v1/me` (contract 3.6): who this key is and what this Aired can do.
class Me {
  const Me({
    required this.contract,
    required this.kind,
    required this.id,
    required this.name,
    required this.thisPc,
    required this.pinnedSimple,
    required this.stations,
    required this.capabilities,
  });

  factory Me.fromJson(Object? json, [String path = 'me']) {
    final f = JsonFields.of(json, path);
    return Me(
      contract: f.integer('contract'),
      kind: f.str('kind'),
      id: f.strOrNull('id'),
      name: f.str('name'),
      thisPc: f.boolean('this_pc'),
      pinnedSimple: f.boolOrNull('pinned_simple') ?? false,
      stations: f.list('stations', MeStation.fromJson),
      capabilities: f.list('capabilities', readString).toSet(),
    );
  }

  /// The version of the contract this Aired was built to.
  final int contract;

  /// `person_key`, `screen` or `assistant`.
  final String kind;
  final String? id;
  final String name;
  final bool thisPc;
  final bool pinnedSimple;
  final List<MeStation> stations;
  final Set<String> capabilities;
}

class MeStation {
  const MeStation({required this.id, required this.name, required this.rights});

  factory MeStation.fromJson(Object? json, String path) {
    final f = JsonFields.of(json, path);
    return MeStation(
      id: f.str('id'),
      name: f.str('name'),
      rights: f.list('rights', readString).toSet(),
    );
  }

  final String id;
  final String name;

  /// `look`, `air`, `log`, `admin`.
  final Set<String> rights;
}
