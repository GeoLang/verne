# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added

- 2026-12-23: curved lines and boundaries of a geodatabase load as straight segments at most
  1 cm from the arc. They were breaking rows that stopped the load. The GeoPackage keeps the
  curves.
- 2026-12-23: a parcel fabric in a geodatabase has a report row with its classes and what is
  lost. The COGO fields of its lines load as numbers.
- 2026-12-23: attribute rules that use `FeatureSetByRelationshipName` are carried when
  the load creates the relationship class they name.
- 2026-12-23: relationship classes are loaded with both keys and their mapping
  table, so ptolemy lists related features after a load and after a delta.
- 2026-12-23: a geodatabase's OBJECTID is loaded as an attribute in a dataset that
  a relationship class is keyed on by it.
- 2026-12-22: geodatabase and feature service attribute rules, and geodatabase
  topology rules, are read, reported one by one and written to the sidecar.
- 2026-12-22: a full extraction checks every row against ptolemy's column types,
  domains, subtypes and constraint rules and lists the rows ptolemy would refuse
  in `breaking_rows`.
- 2026-12-22: a column names the domain bound to it, so ptolemy checks it without
  a subtype.
- 2026-12-22: `verne load` creates attribute rules and topology rules, after the
  features. It fails before its first request when the extraction lists rows that
  break a rule. A topology rule that fails ptolemy's check is left out, printed
  and logged. `--project` attaches the datasets to a ptolemy project, which rules
  that read another dataset need. A delta is checked whole before its first commit
  and needs a tool token with the `ptolemy:arcgis-delta` scope.

### Changed

- 2026-12-23: a relationship class whose mapping table or key field is not loaded
  is reported as unsupported and not created.
- 2026-12-23: a full load saves the ptolemy dataset ids in the extraction's
  `sidecar.json`, and a delta finds its datasets by those ids instead of by name. A
  delta without them fails before its first request and says to run a full load.
- 2026-12-22: date and time columns are `date` in ptolemy, not `string`, and a null
  attribute is written as a null.

### Fixed

- 2026-12-23: an attachment over ptolemy's 32 MB upload limit, a file of about 24
  MB, is printed and not sent, and the load continues, so the rules are created
  and the dataset ids are saved.
- 2026-12-23: a delta uploads the new copy of a replaced attachment before it
  deletes the old one.
- 2026-12-23: two different domains of one name on a service layer, or with no
  name, are created as separate domains, and the report names them.
- 2026-12-22: `&`, `<`, `>`, character references and the spaces beside them are
  kept in KML names and links. They were dropped.
- 2026-12-22: the codes of an integer or float domain are JSON numbers and a date
  range domain has date bounds. Ptolemy refused both domains, so the load stopped.
- 2026-12-22: `&`, `<`, `>` and quotes in subtype names and other values of a
  geodatabase definition are kept. They were dropped with the spaces beside them.
- 2026-12-22: a class with a compound reference that has an EPSG code of its own
  carries its original with the full WKT. It was sent as the code of the
  horizontal part, without the vertical reference.
- 2026-12-17: an attachment request answered with an ArcGIS error in an HTTP 200,
  as when the token expires, is left out and counted. The error was saved as the
  photo and uploaded by `load`. An answer of another size than the service lists
  is left out too.
- 2026-12-17: requests to ArcGIS and to ptolemy stop after 10 minutes, not 30
  seconds, so a page of large polygons or a large commit finishes. A request to
  ArcGIS that gets no answer, or a 429, 502, 503 or 504, is sent up to four times.
- 2026-12-17: `extract --since` writes no deletes for a layer it could not read to
  the end. When a service that does not page sent only its first records, every
  other feature was deleted in ptolemy on load. The report says how many features
  were not checked.
- 2026-12-17: an ArcGIS line with three or more vertices keeps its open end. It
  was written with an extra segment from its last vertex back to its first, so
  roads and rivers were loaded as closed loops with nothing in the report.
  Extract and load every line layer again, and start their deltas from a new
  full extract.
- 2026-12-17: two layers whose names differ only in characters a file name
  cannot have, such as `道路` and `建物` or `Roads (A)` and `Roads [A]`, get a
  file each. They shared one, so the second layer's features were loaded into
  both datasets. Such a name's file now ends in a hash of the name. Extract
  and load these layers again, and start their deltas from a new full extract.

### Changed

- 2026-12-17: geoplumb is locked to 0d0d3fc, with projicio-core 0.7.0.
- 2026-12-12: `verne-gdb` reads a `.gdb` with geoplumb's file geodatabase
  reader and writes `features.gpkg` with geoplumb's GeoPackage writer, in place
  of GDAL, and is always built. `verne-cli`'s `gdb` feature and `verne-gdb`'s
  `gdal` feature are gone, and building needs cmake for the libjpeg-turbo that
  geoplumb links, not GDAL. The report names geoplumb where it named GDAL and
  OpenFileGDB. Datetimes in the feature files are ISO 8601 text such as
  `1951-02-02T01:01:01+00:00`, where GDAL's form was `1951-02-02 01:01:01
  +00:00`. A range domain on a datetime field prints its bounds, where it
  printed `open to open`. A table the reader refuses, such as a compressed
  one, fails the inventory naming it, where GDAL left it out of the listing.
- 2026-09-16: a layer's metadata record is reported `unsupported`, not
  `approximated`, in both the geodatabase and the ArcGIS inventories. Nothing
  verne writes carries dataset metadata, so ptolemy's description, source,
  licence, attribution and keywords stay empty for a loaded dataset.
- 2026-09-16: `docs/index.html` matches the code. The tagline no longer reads as
  though a KML file can be extracted, which only a geodatabase and a service
  can. The ArcGIS card says the attachments that get skipped and the layers that
  cannot page, rather than "every blob" and "all features". A FeatureServer root
  is joined by a MapServer one, and the quick start builds with the `gdb`
  feature before it extracts a `.gdb`, which a default binary refuses.

### Added

- `verne-arcgis`: hosted ArcGIS feature services over their REST API, no GDAL,
  always built. `verne inspect` and `verne extract` take a FeatureServer root
  URL; the token comes from `VERNE_ARCGIS_TOKEN` as an `X-Esri-Authorization`
  header and a public service needs none.
- The REST extraction writes the same feature files, attachments and sidecar a
  geodatabase extraction does, minus the GeoPackage, so `verne load` reads both
  without knowing which it was handed. Features come down `/query` a page at a
  time in EPSG:4326 (the service transforms; no native original rides on the
  inserts), Date attributes are rewritten from epoch milliseconds to RFC 3339,
  and attachments are listed through `queryAttachments` or one feature at a
  time and attributed through object ids.
- Coded and range domains, subtypes with defaults and per-subtype domain
  assignments, and relationship classes paired from their two layer ends are
  carried into the sidecar; a relationship's labels are created empty because
  the REST layer description has none, and the report says so.
- ArcGIS's habit of answering a failed request with HTTP 200 and an error
  object in the body surfaces as an error naming the route.
- The untransformed originals ride on REST inserts too: each page is fetched a
  second time by its object ids in the layer's own reference, and the original
  lands beside the working copy as its EPSG code, or as the reference's WKT
  when only Esri's own authority names it.
- OAuth client_credentials: with `VERNE_ARCGIS_CLIENT_ID` and
  `VERNE_ARCGIS_CLIENT_SECRET` set, verne mints its own token against the
  portal named by `VERNE_ARCGIS_PORTAL` (arcgis.com by default) and re-mints
  it before it expires. A ready `VERNE_ARCGIS_TOKEN` still wins.
- `verne services <portal-url>`: list the feature services a portal holds
  through `sharing/rest/search`, one URL per line, with `--owner` to narrow
  to an account. The same credentials apply, so a private portal lists what
  the token may see.
- A FeatureServer URL ending in a layer id scopes inspect and extract to that
  one layer, which is the shape a portal's item URLs come in, so the listing
  pipes straight into `verne inspect`.
- `--gdb-version` reads a named geodatabase version of a versioned enterprise
  service: the name rides on every query, count, feature page, native pass
  and attachment listing, and a wrong name fails the open loudly. The
  versioning report row says what is deliberately not done: no version
  enumeration or differences, which need the Version Management resource's
  editing privilege and read locks.
- MapServer roots read through the same contract: group layers become
  hierarchy rows and their members flat datasets, raster layers are named for
  terrano and not fetched, per-layer `isDataVersioned` reaches the versioning
  row, and an object id declared only as a field still orders the pages and
  keys the native pass.
- A layer's whole `drawingInfo` is carried verbatim, from a feature service or a
  MapServer alike: the renderer, its symbols, the label classes, the
  transparency, everything the service sent, onto the dataset in the sidecar as
  raw JSON. The load posts it as one symbology rule on that dataset, wrapped in
  `{"format": "esri-drawing-info", "drawingInfo": ...}` at priority 0 with no
  scale bounds, and `verne load`'s summary counts the rules. The field is
  optional, so a sidecar written before it, and every geodatabase and KML
  extraction, still loads. Nothing in the platform reads the format yet, which
  is the one thing the report row now says: it used to say verne read the
  renderer's type and left the symbols on the service. A delta carries no
  drawing info and posts none, because the style the full load created stands.
- `verne extract --since <dir>` diffs a feature service against an earlier
  full extraction and writes only the insert, update and delete operations of
  ptolemy's commit route, paired by object id with a hash deciding changed
  from unchanged; `verne load` commits the delta onto the datasets the first
  load created and creates nothing. Relationship classes are not diffed and a
  layer without an object id field gets no delta, both said in the log. serde_json's `float_roundtrip` is on throughout:
  its best-effort parsing does not round-trip its own shortest output, which
  made server-computed floats hash as changed on every delta.
- A delta asks the service what changed where the service can say. A full
  extraction of a service that tracks changes and publishes
  `changeTrackingInfo.layerServerGens` records those generations in
  `server-gens.json` beside the sidecar; `--since` sends them to
  `extractChanges`, polls the job it starts, reads the change file its result
  URL redirects to, and fetches only the object ids it names through the same
  page machinery a full extraction uses, so date rewriting, the reference the
  geometry arrives in and the untransformed originals stay on one code path.
  The change file is read for its ids alone, never for its geometries. The
  delta records the generations the window ended at. No new flag: `--since`
  picks the path and the report says which ran.
  - The local diff still runs where the server cannot answer, all or nothing
    per run: no generations recorded, change tracking gone, a queryable layer
    with no generation or no object id field, or a refused request. The report
    row gives the reason.
  - A delta on the `extractChanges` path carries the attachment edits too. An
    add or a replacement is fetched off the URL the change file's record names,
    on the service's own host and through the same authed client; a replacement
    or a delete pairs by the service's `globalId` against what the previous
    extraction wrote down, which is why every extraction now records an
    attachment's `globalId` beside it in the sidecar (optional, and absent means
    unpairable, so an old sidecar loads unchanged). An add's parent is named by
    global id, and one that did not itself change is resolved with the service's
    own `where <globalIdField> IN (...)`. A delta's own attachment index lands in
    `attachment-ids/` for the next delta of the chain to pair against. An edit
    that pairs with nothing, and every attachment edit on a layer with no global
    id column, is counted and named in the report rather than guessed at or
    fatal. The report row that used to say attachments are not diffed now says
    what was carried, with counts.
  - A server-reported add is paired against the basis like every other edit
    rather than applied for being an add. A window that ends where the next one
    begins reports the edits on that boundary twice, which a generation scheme
    counting whole windows does on every run and a live service does at the
    edges, so an add of an attachment ptolemy already holds at that size and
    content type is counted as unchanged and dropped with no bytes fetched, and
    one whose size or content type has moved becomes a replacement. Otherwise the
    load would put a second attachment of one name on the feature, which is the
    one state it cannot act on afterwards. The pairing falls back to the object id
    and the name where either side has no global id, and `attachment-ids/` now
    records the object id, size and content type each attachment was last known
    by so a chained delta can make the same judgement. The rows are optional, so
    an index written before them reads as "nothing written down says", and such an
    add is carried as a replacement rather than taken to be the same. The report
    row counts what was skipped as unchanged.
  - `verne load` applies them: an add is an upload, and a replacement is the
    loaded copy deleted and the new bytes uploaded in that order, since ptolemy
    has no route that changes an attachment. The loaded copy is found by name on
    the feature, because ptolemy minted its id and no extraction ever saw one, so
    two attachments of one name on one feature refuses that operation with a
    reason instead of picking one.
  - The local diff carries the attachments as well, so both delta paths do. The
    current ones are listed through `queryAttachments` or one feature at a time
    and paired with what the previous extraction recorded: by `globalId` where
    both sides have one, else by the object id the attachment hangs off and the
    name it is under, which is what lets a service keeping no attachment global
    ids be diffed rather than skipped. A pair whose size or content type moved is
    a replacement and its bytes are fetched, a pair that agrees is counted and
    costs no traffic, a listing that paired with nothing is an add, and a record
    that paired with nothing is a delete, including one whose feature this delta
    deleted: ptolemy's delete writes a new version of the feature and leaves the
    attachments hanging off it, so nothing else would take the blob out. Two
    attachments of one name on one feature is counted and named rather than
    paired, since the loader could not tell them apart either. The report row
    that used to say a local diff learns nothing about a blob now says what was
    diffed, with counts, and the delta writes the same `attachment-ids/` index
    the other path does.
  - The token does not follow the result URL's redirect: it points at a signed
    file on storage, and reqwest only drops `Authorization` across a host
    boundary while the token rides in `X-Esri-Authorization`, so the redirect
    is followed by hand and the signed URL fetched bare.
  - `returnIdsOnly` is not used. On a live service it answers with empty edits
    for windows the async job returns thousands of rows for.
  - A delta on this path is a basis for the next one, so a migration window is
    a chain of cheap deltas rather than one. Each writes an object id index
    into `object-ids/`, a line per row naming the feature id ptolemy holds it
    under and a hash of what was last written, which is the basis it was given
    with its own operations applied. Its feature files cannot serve: they hold
    only the rows it touched, so a row edited in two windows running would
    find no feature id and land as a second copy of itself. A delta with no
    object id index, and a delta whose next run would fall back to the local
    diff, are refused by name rather than mispaired. A missing attachment index
    is not refused: an attachment edit that pairs with nothing is a count and a
    reason.
  - The change hash is FNV-1a rather than the standard library's hasher, whose
    value is documented as not to be relied on across releases: a chained
    delta compares against a hash an earlier run wrote down.
- CI loads a sidecar into a real ptolemy. The `live-load` job starts
  `postgis/postgis:16-3.4` and `ghcr.io/geolang/ptolemy:master` in that order,
  waits on `/api/v1/readyz` so the wait covers the migrations and not just the
  process, mints an HS256 token carrying ptolemy's own claims and the `editor`
  role, and runs `crates/verne-load/tests/live.rs` against it. No GDAL and no
  `--all-features`, since the loader is HTTP.
- `VERNE_REQUIRE_LIVE` makes those tests fail rather than skip when there is no
  ptolemy to load into. Only the `live-load` job sets it, so `cargo test` with
  nothing running still skips them, but a CI job that started ptolemy wrongly
  or exported the wrong variable name now fails instead of passing on three
  skipped tests, which would look like coverage and be none.

### Notes

- 2026-09-16: ArcGIS Pro's mobile geodatabase (`.geodatabase`) stays out of
  scope. GDAL 3.11.5 opens one with its SQLite driver and reports every layer
  as `Geometry: None` with the `Shape` column as `Binary`, because the geometry
  is an Esri ST_Geometry blob, and the OpenFileGDB driver takes `.gdb`
  directories only. `TODO.md` holds the driver runs, the GDAL doc lines and the
  two sample files checked.
