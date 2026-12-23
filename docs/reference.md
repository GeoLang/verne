# Verne reference

[Project overview](../README.md)

[![CI](https://github.com/GeoLang/verne/actions/workflows/ci.yml/badge.svg)](https://github.com/GeoLang/verne/actions)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](../LICENSE)

Verne reads a third-party geospatial source and reports, item by item, whether
GeoLang can hold it exactly, only approximately, or not at all. It reads KML and
KMZ files, Esri file geodatabases, and ArcGIS feature and map services.

`verne extract` writes a geodatabase or a service out as an extraction directory
that ptolemy can load, with a GeoPackage beside it when the source is a
geodatabase. `verne load` creates what the extraction describes in a running
ptolemy. No command writes to the source.

## Scope

Reading a file uses no network and no credentials. Verne does not follow a KML
NetworkLink or fetch an overlay image, so anything behind a URL is reported and
not inspected. It never opens a raster. An inventory does not open attachment
blobs. An extraction does, to write them out.

A service is read over its REST API with read requests only. Some of them are
POSTs, because a list of object ids or a filter clause does not fit in a URL.
`verne load` is the only command that writes, and it writes only to ptolemy.

Every adapter is pure Rust. The geodatabase adapter reads a `.gdb` directory
with geoplumb's file geodatabase reader, so Esri's FileGDB SDK is never loaded.
Building it needs cmake, for the libjpeg-turbo that geoplumb links. A mobile
geodatabase (`.geodatabase`) is not read: GDAL opens it and returns no geometry.

## Usage

```bash
# markdown report on stdout
verne inspect sites.kml

# also write the report as JSON
verne inspect sites.kmz --json sites.json

verne inspect wells.gdb
verne extract wells.gdb --out ./wells-extract --operator you@example.com

# a FeatureServer or MapServer, whole or scoped to one layer id
verne inspect https://host/arcgis/rest/services/Wells/FeatureServer
verne extract https://host/arcgis/rest/services/Wells/FeatureServer \
    --out ./wells-extract --operator you@example.com

# a portal's feature services, one per line: URL, title, (owner)
verne services https://www.arcgis.com --owner your-org-account

# create the extraction in a running ptolemy
export VERNE_PTOLEMY_TOKEN=<bearer token with the editor or admin role>
verne load ./wells-extract --ptolemy http://localhost:3000
```

The CLI includes the `.gdb` reader. KML and KMZ support covers inspection.

Credentials come from the environment and never from arguments, which other
users can read in the process list.

| Variable | Used by | Meaning |
|---|---|---|
| `VERNE_ARCGIS_TOKEN` | `inspect`, `extract`, `services` | ArcGIS token, sent as is. Takes precedence over the client credentials. |
| `VERNE_ARCGIS_CLIENT_ID`, `VERNE_ARCGIS_CLIENT_SECRET` | same | Verne mints a token by OAuth `client_credentials` and mints a new one a minute before it expires. Set both or neither. |
| `VERNE_ARCGIS_PORTAL` | same | Portal the token is minted at. Defaults to `https://www.arcgis.com`. |
| `VERNE_PTOLEMY_TOKEN` | `load` | ptolemy bearer token that may write. Required. |

With no ArcGIS variable set, the service is read anonymously. The client secret
is sent only as the form body of the token request, never in a URL, an error
message or a log line.

## Verdicts

Every row of the report carries one of four verdicts:

- **faithful**: carried without loss, naming the component it goes to.
- **approximated**: carried with something left behind, and the row says what.
  `Losses` has no empty constructor, so an approximated verdict always names a
  loss.
- **unsupported**: no place in GeoLang, with the reason.
- **not applicable**: the source cannot have the thing at all, for example
  versioning in a file geodatabase, which is an enterprise geodatabase feature.

An inventory that cannot be produced is an error, never an empty list, so a
source verne failed to read does not look like an empty one.

## Geodatabases

Inventoried: feature classes and tables with their fields, aliases and domain
bindings, the system and `__ATTACH` tables, feature datasets, coded and range
domains, subtypes, relationship classes, attribute rules, topologies and their
rules, parcel fabrics, attachments, annotation and dimension classes, layer
metadata records, and every catalogue item geoplumb reads no definition for.

geoplumb does not model subtypes, attribute rules or topologies, so verne reads
them from the definition XML in the catalogue.
It also does not model annotation text and symbology, geometric and utility
networks, terrains, mosaic datasets, relationship rules or
contingent values. Verne names those from the catalogue and carries nothing of
them.

The adapter's tests need GDAL's python bindings (`python3-gdal`).
`crates/verne-gdb/tests/fixture.py` builds the test
geodatabases at test time. GDAL cannot write Esri subtypes, attribute rules, an
annotation class, a topology or a parcel fabric, so the fixture writes those
parts as definition XML straight into the catalogue.

### Attribute rules

Each attribute rule is one report row at its class. A carried rule keeps its
Arcade text byte for byte, with its type, triggers, target field, order,
subtypes, triggering fields, error message, error number, severity, description,
and its enabled, editable and batch flags. Ptolemy has no field for the
exclusion from client evaluation, the category, the tags or the check
parameters, so a rule with one of those is approximated.

A rule is unsupported, with the reason, when:

- its Arcade does not parse, or uses a function outside the subset in ptolemy's
  reference, such as `NextSequenceValue`
- it references an external service
- it passes `FeatureSetByName` something other than a string literal, or names a
  class the source does not have
- it passes `FeatureSetByRelationshipName` something other than a string literal,
  or names a relationship class the load does not create for a class the rule
  reads, such as an attachment relationship
- it has no Arcade, as a Data Reviewer check has none
- ptolemy would refuse to create it, as it does a constraint or validation rule
  with no error message
- verne cannot read one of its values

A rule that reads another class says so in its row, because loading it needs
`verne load --project`.

### Topology rules

A topology is one row, approximated: ptolemy has its rules and not the topology
that groups them, the ranks, or the recorded errors and exceptions. Each rule is
a row of its own. These are carried, with the cluster tolerance and the
reference it is in:

| ArcGIS Pro | ptolemy |
|---|---|
| Must Not Overlap (polygon) | `polygons_must_not_overlap` |
| Must Not Have Gaps | `polygons_must_not_have_gaps` |
| Must Be Covered By | `must_be_covered_by_feature` |
| Must Be Covered By Feature Class Of (polygon) | `must_be_covered_by_dataset` |
| Must Not Self-Intersect | `lines_must_not_self_intersect` |
| Must Not Have Dangles | `lines_must_not_have_dangles` |
| Endpoint Must Be Covered By | `line_endpoints_must_be_covered_by` |

Every other rule is unsupported. So is a rule with a recorded error or
exception, and every rule of a topology that has dirty areas, since ptolemy
creates a rule only over data that keeps it. The row gives the counts. The
`T_<id>_*` error classes are not extracted and have no rows.

### Parcel fabrics

The classes of an ArcGIS Pro parcel fabric load as ordinary datasets. A line
class keeps its COGO fields, `Direction`, `Distance`, `Radius`, `ArcLength` and
`Radius2`, and the other fields ArcGIS adds, such as `IsCOGOGround`, `Scale` and
`Rotation`. `CreatedByRecord` and `RetiredByRecord` are text with the GlobalID of
a record.

The fabric is one row, approximated. It names the classes in the fabric's feature
dataset that have a `CreatedByRecord` field, and lists what is lost: building
parcels from lines, hiding historic parcels, the parcel types and fabric version,
and the least squares adjustment. Esri does not document the XML of a fabric's
definition, so verne reads only its name and feature dataset. The fabric's
topology and attribute rules have rows of their own. An ArcMap parcel fabric is
named and nothing more.

Curved lines and boundaries load as straight segments, see
[Curves](#curves).

### What a plain conversion loses

Counted on one USGS National Hydrography geodatabase (41 tables, public domain),
against a GeoPackage written by GDAL's vector translate, the code behind
`ogr2ogr`:

| | in the geodatabase | the GeoPackage keeps | verne carries |
|---|---|---|---|
| domains | 62 | 18 | 62 |
| relationship classes | 10 | 0 | 10 |
| subtypes | 5 sets | 0 | 5 sets |

42 of the 62 domains are used only through subtypes. GDAL has no subtypes, so it
does not see those domains in use and does not write them. GDAL reads all 10
relationship classes and its GeoPackage writer keeps none. Verne reads the
domains and relationship classes through geoplumb and the subtypes from the
catalogue XML, and writes all three into `sidecar.json`.

See [Relationship classes](#relationship-classes) for what a loaded class does.

## Feature services

`verne inspect` and `verne extract` take a FeatureServer or MapServer URL and
read the service resource, each layer and table, `/query` for features, and the
attachment routes for blobs. A URL ending in a layer id, which is the form
`verne services` prints, limits verne to that layer. A relationship whose other
side is outside that layer is reported and not followed.

Inventoried: layers and tables with their fields, aliases and domain bindings,
coded and range domains, subtypes with their defaults and per-subtype domain
assignments, attribute rules, relationships as both ends describe them, attachments, each
layer's drawing info, time settings, metadata records, annotation and dimension
layers, and whether the service fronts versioned data.

Attribute rules come from `queryDataElements` and get the same rows as in a
geodatabase. Only a service with `supportsQueryDataElements` has that resource,
which Esri documents for non-hosted feature services from 10.6. Any other
feature service gets one unsupported row, because whether its data has rules is
unknown, and a map service gets one for attribute and topology rules together.

The REST API does not expose topology rules. A topology layer is one unsupported
row naming its error layers, and none of them is queried or extracted. Extract
the geodatabase behind the service to carry the rules.

A map service adds three kinds of row:

- A group layer. ptolemy has no container above a dataset, so its members
  become separate datasets and the grouping is only a report row.
- A raster layer, named as a terrano item and not fetched.
- Versioning per layer. A MapServer states it per layer rather than once for the
  service, so the report names the layers that front versioned data.

Differences from a geodatabase on disk, each named in the report:

- The service reprojects. Every query asks for EPSG:4326 in `outSR` and verne
  does no coordinate arithmetic. Esri does not document which datum
  transformation the service applies. Each page is fetched a second time by
  object id without `outSR`, and the untransformed geometry is kept on each
  insert with its EPSG code, or its WKT when only Esri's own authority names
  it. When verne cannot state the reference at all, the original is dropped
  and the log says so per layer.
- There is no GeoPackage.
- A relationship read from a layer has no forward or backward label and no
  rules, so ptolemy's labels are created empty.

Features are fetched a page at a time, `maxRecordCount` per page, ordered by the
object id field, until the service stops setting `exceededTransferLimit`. A layer
that caps its answers and cannot page is fetched once, and the log says the rest
was not fetched. A Date attribute arrives as epoch milliseconds and is written as
the RFC 3339 text ptolemy's `date` type takes.

Attachments are listed through `queryAttachments` where the layer supports it
and one feature at a time where it does not. Each blob is downloaded and
attached to its feature through the object ids the feature pass recorded. A blob
whose feature the extraction did not write is skipped and counted.

`--gdb-version <name>` reads one named version of an enterprise service. Every
query carries the name, and a wrong name fails the open. The version tree is not
carried: listing and diffing versions goes through the Version Management
resource, which needs an editing privilege and read-session locks. A service
that tracks changes but publishes no `changeTrackingInfo` is not asked for
changes, because the generation window would have to come from registering a
sync replica, which writes to the server. Both refusals are report rows with the
reason.

A failed request is an error naming the route, including an HTTP 200 whose body
is an ArcGIS error object. An attachment answered with one, or with a byte count
other than the listed size, is left out and counted. A request that gets no
answer, or a 429, 502, 503 or 504, is sent up to four times. A request stops
after 10 minutes.

### Deltas

`verne extract <url> --since <dir>` re-reads a service that was already
extracted and loaded. `<dir>` is the earlier full extraction. Only what changed
is written, as insert, update and delete operations for ptolemy's commit route.
`verne load` commits them onto the datasets the first load created and creates
nothing. `--since` is refused for a geodatabase.

`verne load` saves the ptolemy id of every dataset a full load created in
`ptolemy_dataset_ids` in the extraction's `sidecar.json`, and `--since` copies
them into the delta. Load the full extraction before extracting a delta of it: a
delta with a dataset that has no saved id fails before its first request. Loading
the same extraction again creates new datasets and replaces the saved ids.

A delta takes one of two paths, and the report says which ran and why:

- **Server changes.** A full extraction of a service that publishes
  `changeTrackingInfo.layerServerGens` writes those generations to
  `server-gens.json`. A later `--since` sends them to `extractChanges`, which
  answers with the object ids edited since, and only those rows are fetched.
  The delta records the generations its window ended at.
- **Local diff.** The whole service is fetched again and paired with the
  previous feature files by object id. This runs when the previous extraction
  recorded no generations, the service stopped tracking changes, a queryable
  layer has no generation or no object id field, or the service refuses
  `extractChanges`. One run uses one path for every layer.

On both paths a hash of geometry and properties decides whether a row changed,
and an update keeps the feature id the first extraction minted, so ptolemy keeps
one history per feature.

A delta on the server changes path can be the basis of the next `--since`. It
writes three things into its own directory for that: the generations,
`object-ids/` (per row, the ptolemy feature id and a hash of what was last
written), and `attachment-ids/` (per attachment global id, the object id, size
and content type last seen). A delta without `object-ids/` is refused as a
basis, and so is any delta for a local diff, because both would read every
untouched row as new or deleted.

Attachment edits are carried on both paths:

- The server path takes the attachment edits the change file names. Each is
  paired with the loaded attachment by its `globalId`, falling back to object id
  and name where either side has no global id. An add of an attachment ptolemy
  already holds at the same size and content type is dropped without fetching
  the bytes, since consecutive windows report edits on their shared boundary
  twice. An add whose size or content type differs becomes a replacement. The
  parent of an added attachment is fetched with `where <globalIdField> IN
  (...)` when the parent itself did not change. A layer with no global id field
  has all of its attachment edits skipped and counted.
- The local diff lists attachments the way a full extraction does and pairs them
  the same way. A pair whose size or content type differs is a replacement and
  its bytes are fetched. A pair that agrees costs no request. A listing with no
  pair is an add, and a record with no pair is a delete. That includes the
  attachments of a deleted feature, because ptolemy's feature delete leaves its
  attachments in place. Two attachments of one name on one feature are counted
  and skipped.

`verne load` first sends every operation of the delta through ptolemy's check
routes. Domains, subtypes, constraint rules and topology rules run over the
operations applied to each `main`. If the check finds any violation, no batch is
committed, and `verne load` prints every violation and adds it to the log in the
delta's `sidecar.json`. A dataset that covers another in a topology rule is
checked and committed before the one it covers.

Calculation rules do not run on a delta, so the values ArcGIS computed are kept.
ptolemy allows that only for a tool token, so a delta needs `VERNE_PTOLEMY_TOKEN`
to be an HS256 JWT signed with ptolemy's `PLATFORM_JWT_SECRET` and with these
claims:

```json
{
  "sub": "<the user who ran the full load>",
  "exp": 1798761600,
  "token_use": "tool",
  "scope": ["ptolemy:read", "ptolemy:write", "ptolemy:arcgis-delta"]
}
```

`sub` must have a write grant on every dataset, which the user who ran the full
load has. A token with a `role`, `admin` included, is refused with a message that
names the scopes. The same tool token can run a full load without `--project`.

ptolemy checks each commit again. A delta of more than 500 operations on one
dataset is several commits, so a topology rule that holds only once two of them
are applied passes the check and is refused at the first one. A delta
that moves or deletes a covering feature together with the feature it covers is
refused by the check, because the covering dataset is checked first.

Not carried by a delta, and named in the log: relationship classes are not
diffed, a layer with no object id field cannot be paired, and a layer that
disappeared from the service keeps its features in ptolemy.

## Extraction

`verne extract` writes into the `--out` directory:

```
features.gpkg   geodatabase only: features and attributes in the source's own
                reference, written by geoplumb with OBJECTID as the fid,
                because relationship classes key on OBJECTID and the reader
                gives it as the feature id, not a field
features/       one file per dataset, one JSON line per feature, each line an
                insert operation for ptolemy's commit route, in EPSG:4326 with
                the original geometry beside it
attachments/    the attachment blobs, one file each
sidecar.json    datasets, column schemas, coded and range domains, subtypes,
                attribute rules, topology rules, relationship classes,
                attachments, symbology, breaking rows, and the log
```

An extraction of a service that publishes a generation window also writes
`server-gens.json`. A delta writes `attachment-ids/`, and a server changes delta
also writes `object-ids/`. Only a later `--since` reads these.

The structs in `sidecar.json` match ptolemy's request bodies field for field, so
the loader posts them without translating. These fields differ:

- A subtype's `domain_assignments` names its domains, and a relationship class
  and a topology rule name their datasets. Those rows have no ids until the load creates them,
  so the sidecar holds names and the loader substitutes the ids.
- `ptolemy_dataset_ids` is never posted, see [Deltas](#deltas).
- An attachment names a file in `attachments/`, and the loader base64-encodes it
  into the body.
- A dataset's drawing info is the source's own document. The loader wraps it in
  a tag naming its format and posts it as ptolemy's free-form symbol.

A dataset also has the reference its original geometry is in, `native_srid` or
`native_crs_wkt`, and `source_catalog_id`, the id ArcGIS knows the class by,
which is how ptolemy finds the dataset a rule names in `FeatureSetByName`.

### Breaking rows

Ptolemy refuses a commit with a row that breaks a domain, a subtype, a column
type or a geometry type, and refuses to create a constraint rule that a stored
row breaks. A full extraction runs the same checks, with ptolemy's own code,
over every row it wrote. A row that fails is still written. It is listed in
`breaking_rows` with its dataset, the rule, its object id, its feature id and
the message, and the log has one entry per rule that is broken. `verne load`
stops before its first request while there are any. Fix the rows in ArcGIS and
extract again.

Constraint rules are evaluated for rows as they are. When a rule computes with
geometry, filters or orders a FeatureSet, or reads its distinct values or
statistics, only PostGIS can answer, so verne does not check that rule. The log
says so, and ptolemy checks the rows when the load creates the rule. A rule that
raises an error on a row breaks it, as in ptolemy. A geodatabase rule that reads
`$feature.OBJECTID` does that on every row, unless a relationship class is keyed
on it, because the row id is not a property otherwise. A disabled rule is not
evaluated.

A delta checks no rows. The load sends it to ptolemy's check first.

### Why the features are written twice

The features are in the GeoPackage and again in `features/`. `verne-load` reads
no GeoPackage. Reading one with a SQLite crate would mean decoding GeoPackage
geometry headers and re-deriving JSON types from SQLite's dynamic ones, work the
extraction has already done. One line per feature also lets the load stream the
file.

The extraction mints the feature ids, and ptolemy's insert accepts them as
`feature_id`. The load reads nothing back, so an attachment can only name its
feature by an id already written down.

### Attachments

An Esri `__ATTACH` table is carried when a media relationship points at it. Each
blob is attached to its feature. ptolemy's attachment holds the bytes, name,
content type and size. Every other column of the source row goes into its
metadata JSON, which ptolemy stores and nothing in the platform reads.

Two cases are skipped, counted in the log with the reason: a blob table no media
relationship points at, since nothing says which class it belongs to, and an
`__ATTACH` row whose key matches no feature the extraction wrote.

A service attachment's `globalId` is recorded beside the blob in the sidecar.
ptolemy mints its own attachment id and the extraction never sees it, so the
global id is what a later delta pairs an edit on. A geodatabase extraction has
none, and an edit to an attachment without one is reported as unpairable.

ptolemy takes an attachment upload of at most 32 MB, which is a file of about
24 MB as base64. A larger file is not sent: the load prints its name, feature and
size, and continues. The load also continues after a 413 from a ptolemy with a
lower limit. Any other refused upload stops the load.

ptolemy reads a commit with axum's 2 MB default body limit, so an insert over
1 MB is not written to the feature file. A geodatabase row that size stays in the
GeoPackage, and the log names the rows and their sizes.

### Relationship classes

The load creates each class with its datasets, key fields, cardinality, labels and
composite flag. ptolemy compares the key fields, so
`GET /api/v1/features/{id}/related` lists the related features of a loaded
feature, and a delta that changes a key moves the row to its new parent. The
mapping table of a many-to-many or attributed class is loaded as a dataset of its
own, and the class names it with its two key fields.

A geodatabase's row id, `OBJECTID`, is not a field. It is loaded as an attribute
only in a dataset that a class is keyed on by it. A feature service's object id
is always loaded.

A class is not created, and its report row says why, when one of its tables or
its mapping table is not loaded, or when a key is not a field of its table.

Lost, and named in the class's report row:

- ptolemy does not delete the related rows of a deleted origin row, as ArcGIS
  does for a composite class. It stores the flag.
- ptolemy does not fill in an `OBJECTID` or a `GlobalID` key on a feature created
  there, so that feature has no related features until the key is given a value.
- Relationship rules. The labels of a feature service's class are also lost.

### Domains

ptolemy has one domain of each name per dataset. When a service layer has two
different domains of one name, the second is created with a number after its name.
A domain with no name is created with the name of its field. The report names each
one, and a field stays bound to its own domain.

For a domain bound directly to a field, the GeoPackage also keeps the domain's
description and its split and merge policies, which ptolemy has no field for.
A domain used only through a subtype is not in the GeoPackage at all, see the
table above.

### Symbology

A feature or map service publishes each layer's `drawingInfo`: renderer,
symbols, class breaks or unique values, label classes and transparency. The
whole object goes into the sidecar unchanged, and the load posts it as one
symbology rule wrapped in `{"format": "esri-drawing-info", "drawingInfo": ...}`.
`min_scale`, `max_scale` and `filter_expression` are left unset, which ptolemy
reads as every scale and every feature.

Ptolemy serves the stored document as `drawingInfo` and can translate supported
renderers to MapLibre style layers through `/api/v1/datasets/{id}/style`. In
ViewTopia, add the dataset through the Vector Tiles panel to use that translated
style. The style endpoint reports unsupported symbols and label properties. A
geodatabase's separate layer files are outside the extraction scope, and service
delta runs leave the previous style in place.

### Field aliases and types

Each Esri field alias goes onto ptolemy's dataset schema as the field's `alias`.
ptolemy stores it and no screen in the platform shows it yet, which the report
says.

Column types map onto ptolemy's schema field types: string, integer, float,
boolean, array, object and date. A date and time column is a `date`. A
geodatabase value with no time zone is written as UTC, and the log counts them.
A date-only or time-only column, a binary column or a list gets the nearest
type, and the report and the log name the column and its source type. A binary
column is declared a string and no value is written into it. Bytes reach
ptolemy only through an attachment relationship.

A column names the domain bound to it, and ptolemy checks the values against it.
A domain ptolemy refuses is not carried and its row says why: a coded date
domain, a range with one end open, or a code that is not a value of the domain's
type.

A null attribute is written as a null. Arcade in ptolemy raises on a property
the feature does not have, and ptolemy fills a missing one with its subtype's
default.

### The extraction log

The log has one entry per report row: carried, carried with the report's losses,
or skipped with a reason. The verdict decides whether an entry reads as carried
or approximated, so the report and the log agree. The log also records losses
that only show up while reading rows:

- a geodatabase domain used by several datasets becomes one ptolemy domain per
  dataset, and the copies are independent
- a subtype default arrives as the text the definition XML holds
- a row with no shape in a class that has geometry is written with an empty
  geometry
- a row whose insert is over 1 MB is not written
- an `__ATTACH` row that matches no feature is not attached

`--operator` and an RFC 3339 timestamp are recorded in every log. `--operator`
is required.

## Loading

`verne load` sends nothing when `breaking_rows` in the sidecar is not empty. It
prints every row and fails. Fix the rows in ArcGIS and extract again.

A full load writes in this order:

1. Per dataset: the dataset, its domains, its schema, one symbology rule from
   its drawing info, its subtypes and a branch called `main`.
2. The topology check, see below.
3. The features of every dataset.
4. The relationship classes, then the attachments.
5. The attribute rules, then the topology rules that passed the check. A
   calculation rule created earlier would recompute the values ArcGIS stored.

The topology check sends the features of each dataset a topology rule names, and
the rules, through ptolemy's `/api/v1/checks` routes, which write nothing. A rule
that fails is not created. `verne load` prints it with the rows that break it and
adds both to the log in `sidecar.json` as skipped, and the load continues. Two
rules of one kind on one dataset go in separate checks, because ptolemy's answer
names a rule only by its kind. A violation of anything but a topology rule fails
the load before any feature is written. A rule on a dataset with no features is
created without a check.

An attribute rule that reads another dataset with `FeatureSetByName` works in
ptolemy only when both datasets are in one project. Without `--project`, a load
with such a rule fails before its first request and names each rule and the
dataset it reads:

```bash
verne load ./water-extract --ptolemy http://localhost:3000 --project <project uuid>
```

`--project` attaches every dataset to that project. A new dataset is private, so
only the project's members and users with a grant can read it. The token's user
must be `editor` or `owner` of the project. ptolemy refuses a tool token on that
route, so use a token with the `editor` or `admin` role. A delta does not take
`--project`.

Features are committed in batches of up to 500, and a batch is sent early when
the next feature would take it past 1 MB, to stay inside axum's 2 MB default. The
features sent to a check use the same batches.

Z and M values are kept: the WKB uses the ISO encoding and PostGIS stores both.
The dataset's `geometry_type` names only 2D shapes, and the report says so.

On a delta, `verne load` finds each dataset by its saved id and commits to its
`main` branch. It checks the whole delta, commits the operations and applies the attachment edits,
see [Deltas](#deltas) for the check and the token it needs. An add is an upload. A
replacement uploads the new bytes and then deletes the loaded copy, since
ptolemy has no route that changes an attachment. A replacement over ptolemy's
size limit is printed and the loaded copy stays. The loader finds the loaded
copy by name on the feature:

- two attachments of that name on the feature: the edit is refused and printed
- none, on a replacement: the bytes are uploaded as a first copy and printed
- none, on a delete: nothing is deleted and it is printed

There is no rollback. A load that fails part way leaves what it created, and the
error names the route that refused it. A request stops after 10 minutes and is
not sent again. That includes the one request that runs a check. ptolemy's debug
build ran an overlap check over 20,000 square polygons in 15 seconds.

The loader creates the datasets itself, because ptolemy gives the creator an
admin grant on a dataset and every write route checks the caller's role. A
token for someone else's datasets would need a grant the loader cannot create.

### Coordinates

ptolemy's commit reads every WKB as EPSG:4326, so every dataset declares `srid`
4326 and the feature files are transformed into it by geoplumb (geodatabase) or
by the service (feature service). The GeoPackage is not transformed and keeps the
source's reference, so the two outputs hold different coordinates for the same
features. The log says so for each class.

Each transformed feature also carries `native_geometry_wkb_hex`, the untouched
geometry, with `native_srid` when one EPSG code names the reference, or
`native_crs_wkt` (WKT2) when none does, as with a compound reference such as
NAD83 with NAVD88 height. ptolemy stores it and returns it byte for byte from
`GET /api/v1/branches/{id}/features/{feature}/native`. A reference that cannot
be stated at all keeps its original in the GeoPackage only, and the log says so.

geoplumb transforms x and y through projicio and leaves z and m as they are.
Neither projicio nor verne reports the accuracy of the chosen operation, so the
report names the loss without a number. `crates/verne-gdb/tests/fixture.py` builds a NAD83 / UTM
zone 19N class with one point at easting 500000, and the test checks the loader
would send a longitude near 69 degrees west.

A class that cannot be reprojected, because it has no spatial reference or
projicio knows no operation for the pair, has its features skipped for the load. Its
dataset, schema, domains and subtypes are still created, the features stay in
the GeoPackage, and the log gives the reason.

### Curves

ptolemy takes no curves, so each arc of a geodatabase becomes straight segments
at most 1 cm from it. The ends of an arc do not move, and an arc shared by two
features gets the same vertices in both. The log has the number of rows with
curves per class. The GeoPackage keeps the curves.

- Arcs are made straight before the transformation, because an arc in one
  reference is not an arc in another. The original geometry sent to ptolemy has
  the same straight segments, since ptolemy cannot transform or split a curve.
- The centimetre is converted to the unit of the class's reference, such as feet.
  In a geographic reference it is the angle that is 1 cm long on the equator, at
  every latitude, so features at different latitudes agree on a shared arc.
- An arc that needs more than 100,000 segments is not converted. Its row is
  written with an empty geometry and counted in the log.
- Bezier curves and elliptic arcs are not kept within 1 cm. geoplumb reads them as
  straight segments the way GDAL does, elliptic arcs at one vertex per 4 degrees,
  and the GeoPackage has those segments too.

## Tests and the demo

`crates/verne-arcgis/tests/live.rs` inventories and extracts a real service when
`VERNE_ARCGIS_URL` is set, and skips otherwise. CI sets none.

`crates/verne-load/tests/live.rs` loads a sidecar into a real ptolemy when
`VERNE_PTOLEMY_URL`, `VERNE_PTOLEMY_TOKEN` and `VERNE_PTOLEMY_DELTA_TOKEN`, a
tool token as under [Deltas](#deltas), are set. With `VERNE_REQUIRE_LIVE`
set, a missing ptolemy fails the tests instead of skipping them. The CI
`live-load` job starts `postgis/postgis:16-3.4` and
`ghcr.io/geolang/ptolemy:master`, waits on `/api/v1/readyz`, mints an HS256
token with the `editor` role and a tool token, and runs these tests with `VERNE_REQUIRE_LIVE`
set.

`demo/migration-loop.sh` runs a full extract, load, delta and delta load against
a live service and a scratch ptolemy, then checks the counts through ptolemy's
ArcGIS FeatureServer routes. It reads `PTOLEMY_URL`, `VERNE_PTOLEMY_TOKEN`,
`SERVICE_URL` (defaults to Esri's public Wildfire sample) and `OUT`. With
`--force-ops` it edits a copy of the full extraction first, so the delta carries
an insert, an update and a delete even when the service has not changed.

## Writing an adapter

Implement `verne_core::Source` in any crate that depends on `verne-core`. The
trait has two methods, `describe` and `inventory`, both taking `&self`, and an
associated error type. There is no registry or dynamic loading: the binary's
build picks the adapters.

## Crates

```
verne-core     inventory model, verdicts, reports, and the sidecar model
verne-kml      KML and KMZ adapter
verne-gdb      Esri file geodatabase adapter and extraction, through geoplumb
verne-arcgis   ArcGIS feature and map service adapter and extraction
verne-load     ptolemy loader
verne-cli      the verne binary
```

## License

AGPL-3.0-or-later, see [LICENSE](../LICENSE).

Copyright (C) 2026 Grok Image Compression Inc.
