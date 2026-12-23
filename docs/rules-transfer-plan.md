# Attribute rules and topology rules into Ptolemy

A checked box is built and in `docs/reference.md`, an unchecked one is not.
The plan carries Esri attribute rules and geodatabase topology rules out of
file geodatabases and feature services into Ptolemy. It starts after
Ptolemy's rule engine runs on commits, as planned in
`ptolemy/docs/data-rules-plan.md`. A rule Ptolemy cannot run gets a report
row as not carried, with the reason. Contingent values, relationship
rules, geometric and utility networks stay as they are now: named from the
catalogue and not carried.

## What is carried

An attribute rule is carried as the Arcade text ArcGIS stores, unchanged,
with its rule type (calculation, constraint or validation), its triggers,
its error message and its enabled flag. A calculation rule also needs its
target field, its evaluation order and its subtype code to mean the same
thing in Ptolemy, so those travel too.

A topology rule is carried when Ptolemy checks its kind and the source has
no recorded error or exception for it, as under Topology rules below:

| Esri constant | Value | ArcGIS Pro name | Carried |
|---|---|---|---|
| `esriTRTAreaNoOverlap` | 3 | Must Not Overlap | yes |
| `esriTRTAreaNoGaps` | 1 | Must Not Have Gaps | yes |
| `esriTRTAreaCoveredByArea` | 7 | Must Be Covered By | yes |
| `esriTRTAreaCoveredByAreaClass` | 4 | Must Be Covered By Feature Class Of | yes |
| `esriTRTLineNoSelfIntersect` | 40 | Must Not Self-Intersect | yes |
| `esriTRTLineNoDangles` | 21 | Must Not Have Dangles | yes |
| `esriTRTLineEndpointCoveredByPoint` | 42 | Endpoint Must Be Covered By | yes |
| every other rule in `esriTopologyRuleType` | | | no, report row |

Constants and values are from the ArcObjects `esriTopologyRuleType` reference
(https://desktop.arcgis.com/en/arcobjects/latest/net/esriTopologyRuleType.htm).
Pro's polygon rules page
(https://pro.arcgis.com/en/pro-app/help/editing/geodatabase-topology-rules-for-polygon-features.htm)
gives the two covered-by rules different tests: Must Be Covered By needs one
polygon of the other class to cover each polygon, Must Be Covered By Feature
Class Of passes with several polygons together.
Ptolemy checks both, each with its own test.

## Where the rules are

### File geodatabase

GDAL's OpenFileGDB driver does not read either kind of rule. Its write
sources in `ogr/ogrsf_frmts/openfilegdb/` mention topologies only as the
catalogue item type `{767152d3-ed66-4325-8774-420d46674e07}` "Topology" and
the item relationship "FeatureClassInTopology", and have no
`AttributeRule` at all. geoplumb hands back the `GDB_Items.Definition` blob
whole, as it does for subtypes, so both are read from that XML the way
`definition::parse` in `crates/verne-gdb/src/definition.rs` reads
`Subtypes` today.

The element names below were read from two public geodatabases with GDAL
3.13.3: Esri's Address Data Management sample
(`localgovernment.gdb`, ArcGIS Online item
`e3be364967e3457498e59c446f1df169`) for attribute rules, and the Puerto Rico
1970 shoreline (`Shoreline_PR_Main_Island_1970_Topology.gdb`, item
`b48ee0fcf1a44f4782eb3916c88aa933`) for a topology. Both use the namespace
`http://www.esri.com/schemas/ArcGIS/10.8`.

Attribute rules sit inside the class's own `DEFeatureClassInfo` or
`DETableInfo`, after `Subtypes`:

```xml
<AttributeRules xsi:type='typens:ArrayOfAttributeRule'>
  <AttributeRule xsi:type='typens:AttributeRule'>
    <ID>1</ID><Name>Rule for Address Points</Name>
    <Type>esriARTCalculation</Type><EvaluationOrder>1</EvaluationOrder>
    <FieldName>ADDRESSPTID</FieldName><SubtypeCode>-1</SubtypeCode>
    <Description></Description><ErrorNumber>-1</ErrorNumber>
    <ErrorMessage></ErrorMessage><UserEditable>true</UserEditable>
    <IsEnabled>true</IsEnabled>
    <ReferencesExternalService>false</ReferencesExternalService>
    <ExcludeFromClientEvaluation>true</ExcludeFromClientEvaluation>
    <ScriptExpression>...</ScriptExpression>
    <TriggeringEvents xsi:type='typens:ArrayOfString'>
      <String>esriARTEInsert</String>
    </TriggeringEvents>
    <CheckParameters xsi:type='typens:PropertySet'>...</CheckParameters>
    <Category>2147483647</Category><Severity>-1</Severity><Tags></Tags>
    <Batch>false</Batch>
    <RequiredGeodatabaseClientVersion>12.3</RequiredGeodatabaseClientVersion>
    <CreationTime>2021-05-20T11:37:56</CreationTime>
  </AttributeRule>
</AttributeRules>
```

The arcpy attribute rule properties page
(https://pro.arcgis.com/en/pro-app/3.4/arcpy/functions/attribute-rule-properties.htm)
documents the same properties in camel case. `Type` is one of
`esriARTCalculation`, `esriARTConstraint` and `esriARTValidation`.
`TriggeringEvents` lists `esriARTEInsert`, `esriARTEUpdate` and
`esriARTEDelete`. `TriggeringFields`, from the same page, restricts an
update trigger to edits of the listed fields.

Both rules in the sample read another class with
`FeatureSetbyName($datastore, "{6B616E1A-1F14-44C6-A17D-0E8D88FF52F3}", ['*'])`.
The string is the `UUID` column of the `GDB_Items` row for
`SiteAddressPoint`, not a class name. geoplumb's `CatalogItem` in
`elements/filegdb/items.rs` reads `Name`, `Path`, `Type`, `Definition` and
`Documentation` and not `UUID`, so geoplumb needs a `uuid` field before a
reference can be resolved.

The arcpy page also has `subtypeCodes`, a list, and says that `subtypeCode` is
-1 for a rule on all subtypes or on several. Verne reads the codes under a
`SubtypeCodes` element or a `subtypeCodes` property when there is one. No file
or service that has it was found, so the element name is a guess from the arcpy
name.

A topology is a `GDB_Items` row of type
`{767152D3-ED66-4325-8774-420D46674E07}` whose definition root is
`DETopology`. Esri's `GdbExchange.xsd` (the 9.2 schema, copied in
`OpenSextant/giscore` at
`src/main/java/org/opensextant/giscore/input/gdb/GdbExchange.xsd`) defines
`DETopology` as `ClusterTolerance`, `ZClusterTolerance`,
`MaxGeneratedErrorCount`, `FeatureClassNames` and `TopologyRules`, and
`TopologyRule` as `HelpString`, `RuleID`, `Category`, `Name`, `GUID`,
`TopologyRuleType`, `OriginClassID`, `OriginSubtype`, `DestinationClassID`,
`DestinationSubtype`, `TriggerErrorEvents`, `AllOriginSubtypes` and
`AllDestinationSubtypes`. The shoreline topology matches that schema and adds
`TopologyID`:

```xml
<DETopology xsi:type='typens:DETopology' ...>
  <CatalogPath>\Shoreline_1970\Shoreline_1970_Topology</CatalogPath>
  <Name>Shoreline_1970_Topology</Name><DatasetType>esriDTTopology</DatasetType>
  <DSID>18</DSID> ...
  <ClusterTolerance>0.001</ClusterTolerance><ZClusterTolerance>0.001</ZClusterTolerance>
  <MaxGeneratedErrorCount>-1</MaxGeneratedErrorCount>
  <FeatureClassNames xsi:type='typens:Names'><Name>Shoreline_PR_Main_Island_1970</Name></FeatureClassNames>
  <TopologyRules xsi:type='typens:ArrayOfTopologyRule'>
    <TopologyRule xsi:type='typens:TopologyRule'>
      <HelpString></HelpString><RuleID>3</RuleID><Name></Name>
      <GUID>9598559F-ABEB-4D07-9860-CF7183ED0C8C</GUID>
      <TopologyRuleType>esriTRTLineNoDangles</TopologyRuleType>
      <OriginClassID>16</OriginClassID><DestinationClassID>16</DestinationClassID>
      <TriggerErrorEvents>false</TriggerErrorEvents>
      <AllOriginSubtypes>true</AllOriginSubtypes><AllDestinationSubtypes>true</AllDestinationSubtypes>
    </TopologyRule>
  </TopologyRules>
  <TopologyID>1</TopologyID> ...
</DETopology>
```

`OriginClassID` and `DestinationClassID` equal the `DSID` element of the
participating class's `DEFeatureClassInfo`: 16 in this file. `Definition`
gets a `dsid` field so the scan can map class ids to tables. GDAL writes one `DSID`
into several classes, so a rule whose class id belongs to more than one class
is not carried.

The topology's errors are four feature classes named
`T_<TopologyID>_DirtyAreas`, `_PointErrors`, `_LineErrors` and `_PolyErrors`,
each a `DEFeatureClassInfo` with a `ControllerMemberships` entry naming the
topology. The error classes have the fields `OriginClassID`, `OriginID`,
`DestClassID`, `DestID`, `TopoRuleType`, `TopoRuleID` and `IsException`. The
shoreline file has 1,008 recorded errors, 939 of them dangles, none marked
as an exception. `scan::role` gives these classes `TableRole::User` today,
so they are inventoried and extracted as datasets. The plan gives them a
role of their own and leaves them out of the extraction.

### Feature services

Attribute rules are not in the layer resource. They come from
`{service}/FeatureServer/queryDataElements?layers=[ids]&f=json`
(https://developers.arcgis.com/rest/services-reference/enterprise/query-data-elements-feature-service/),
added at 10.6 and present when the service resource has
`supportsQueryDataElements: true`, which Esri documents for non-hosted
services only. The answer is `layerDataElements`, one `{layerId,
dataElement}` per layer. A public 11.x service
(`apps.firstmaptest.delaware.gov/.../AttributeRuleTEST/FeatureServer`)
answers with `dataElement.attributeRules`, each rule having `id`, `name`,
`type`, `evaluationOrder`, `fieldName`, `subtypeCode`, `description`,
`errorNumber`, `errorMessage`, `userEditable`, `isEnabled`,
`referencesExternalService`, `excludeFromClientEvaluation`,
`scriptExpression`, `triggeringEvents`, `checkParameters`, `category`,
`severity`, `tags`, `batch` and `creationTime`. Its rule reads another class
with `FeatureSetByName($datastore, "{546CA358-...}", ...)`, and each data
element carries a `catalogID` in the same braced form, so a reference
resolves to a layer through `catalogID`. A reference to a class the service
does not publish has no layer to resolve to.

A topology appears from 10.8.1 as a layer with `"type": "Topology Layer"`,
whose `subLayerIds` are its error and dirty area layers, and the service
resource lists it in `controllerDatasetLayers.topologyLayerIds`
(https://developers.arcgis.com/rest/services-reference/enterprise/feature-service/).
The REST reference documents no property holding the topology's rules.
Whether `queryDataElements` on the topology layer id answers with a
`DETopology`-like element and its rules is not documented, and no public
service with a topology layer was found to try it on. Until a captured
response shows the rules, a topology layer gets an unsupported row with the
reason that the service does not expose its rules. `Layer::queryable` in
`crates/verne-arcgis/src/service.rs` returns true for a `Topology Layer`
today, so the plan adds it, and its error sublayers, to the kinds that are
not queried.

### Map services

The REST reference documents `queryDataElements` for feature services only.
A MapServer exposes neither attribute rules nor topology rules, and the
report has one unsupported row for both.

## Mapping to Ptolemy

### Attribute rules

| Geodatabase element | REST property | Ptolemy `attribute_rules` column |
|---|---|---|
| `Name` | `name` | `name` |
| `Type` | `type` | `rule_type`: `calculation`, `constraint`, `validation` |
| `TriggeringEvents` | `triggeringEvents` | `trigger_event`: `insert`, `update`, `delete`, comma-separated |
| `FieldName` | `fieldName` | `field_name` |
| `ScriptExpression` | `scriptExpression` | `expression`, unchanged |
| `ErrorMessage` | `errorMessage` | `error_message` |
| `IsEnabled` | `isEnabled` | `enabled` |
| `EvaluationOrder` | `evaluationOrder` | `execution_order` |
| `SubtypeCode`, `SubtypeCodes` | `subtypeCode`, `subtypeCodes` | `subtype_codes`, null for -1 and no list |
| `TriggeringFields` | `triggeringFields` | `triggering_fields` |
| `UserEditable` | `userEditable` | `is_editable` |
| `ErrorNumber` | `errorNumber` | `error_number`, null for -1 |
| `Severity` | `severity` | `severity`, 1 to 5, null for -1 |
| `Description` | `description` | `description` |
| `Batch` | `batch` | `batch` |
| `ExcludeFromClientEvaluation` | `excludeFromClientEvaluation` | none |
| `Category` | `category` | none |
| `Tags` | `tags` | none |
| `CheckParameters` | `checkParameters` | none |

A validation rule is sent with an empty `trigger_event`. Ptolemy runs it on
demand, not on commits. A batch calculation rule, `Type`
`esriARTCalculation` with `Batch` true, is sent the same way: Arcade text
unchanged, the batch flag, an empty `trigger_event`, its error message and
its enabled flag. Ptolemy runs it on demand over existing rows, from its
stage 5.

`AttributeRuleDefinition` in `ptolemy-storage/src/attribute_rules.rs` is the
create body. A rule that is excluded from client evaluation, or has a category,
tags or check parameters, is approximated, and the row lists each one. A rule
with none is `-1` in the category from a feature service and `2147483647` in a
geodatabase, and a service sends its check parameters as a `PropertySet` with
no items.

A rule is not carried, with a row giving the reason, when:

- its text calls an Arcade function outside Ptolemy's subset, such as
  `NextSequenceValue` in the Delaware service's rule, and the row lists
  the functions,
- `ReferencesExternalService` is true, or it reads `FeatureSetByPortalItem`,
- a `FeatureSetByName` argument is not a string literal, or its literal
  matches no class the extraction writes,
- `Type` is a value other than the three above,
- a `FeatureSetByRelationshipName` name is not a string literal, or the load
  creates no relationship class of that name for a class the rule reads. Ptolemy
  refuses every write that runs a rule naming a class it does not have,
- Ptolemy's create route would refuse it: a constraint or validation rule with
  no error message, a batch constraint, or a rule that is neither batch nor
  triggered,
- it has no Arcade, which is how ArcGIS stores a Data Reviewer check, or verne
  cannot read one of its values.

The subset check runs at `verne inspect`, with no Ptolemy running, through
Ptolemy's `ptolemy-arcade` crate. `verne-core` takes it as a git
dependency, as `verne-gdb` takes geoplumb. The crate has to expose a parse
that lists the functions an expression calls and the `FeatureSetByName`
literals it passes, and an evaluation of a constraint rule over a row, used
under Breaking rows below. One crate serves both Verne's verdict and
Ptolemy's engine, so the two cannot disagree on what is in the subset.

`NewAttributeRule` in `crates/verne-core/src/sidecar.rs` mirrors the create
body. `DatasetPlan` gets `attribute_rules: Vec<NewAttributeRule>`.

### Dataset references

The Arcade text is stored unchanged. Each Ptolemy dataset Verne creates
records the source class's catalogue id: the `GDB_Items` `UUID` for a
geodatabase class, the data element's `catalogID` for a service layer.
`NewDataset` gets `source_catalog_id`, and Ptolemy's dataset create route
takes it, a Ptolemy change. Ptolemy resolves a `FeatureSetByName` literal
by that id or by dataset name. A service layer renamed with its layer id
appended, as `dataset_plans` in `crates/verne-arcgis/src/extract.rs` does
for a repeated name, still resolves through its id.

A FeatureSet query on another dataset reads that dataset's `main` branch,
whatever branch the commit is on. Ptolemy finds another dataset only in the
rule dataset's project, so loading a rule that reads one needs
`verne load --project`, and its report row says so.

### Topology rules

Ptolemy has no topology rule table today: `039_drop_topology_rules.sql`
dropped it. The Ptolemy plan adds the route. Verne sends one body per
carried rule: the rule kind, the origin dataset, the destination dataset
for covered-by and endpoint rules, and the origin and destination subtype
codes when `AllOriginSubtypes` or `AllDestinationSubtypes` is false. Each
rule also carries the topology's `ClusterTolerance` and the source CRS that
tolerance is in, as `tolerance_srid`, or `tolerance_crs_wkt` when no EPSG
code names it, the convention of `native_srid` and `native_crs_wkt` on a
feature. Ptolemy checks the rule in that CRS, so a tolerance of 0.001 m
means 0.001 m in Ptolemy too. `NewTopologyRule` sits at the top of the
sidecar beside `relationships`, naming its datasets by name, as
`NewRelationship` does.

Ptolemy stores no topology errors or exceptions. A rule is created only
over clean source data: none of the topology's `T_<n>_*` error classes has
a row whose `TopoRuleID` is the rule's `RuleID`, and `T_<n>_DirtyAreas` is
empty. A dirty area marks edits not yet validated, so its rules' errors are
not known. A rule that fails either test is not created, and its report row
gives the count of errors and of exceptions, or of dirty areas. In the
shoreline file, Must Not Have Dangles has 939 errors and is not carried.

A rule over clean source data then goes through Ptolemy's check-only route
before any feature is written, as under Order of writes. A rule that fails
there is not carried either, its report row lists the rows that break it,
and the load continues without it.

The loss each carried topology row lists: a topology groups its rules under
one name, one tolerance and one set of ranks (`Weight`, `XYRank`, `ZRank` in
`ControllerMemberships`), and Ptolemy has the rules only.

## Breaking rows

Creating a domain, subtype, attribute rule or topology rule in Ptolemy
checks the rows already stored, and the create is refused with a list of
the rows that break it. A commit that breaks one is refused the same way.

Verne checks the source rows before the load writes anything. A full `verne
extract` writes every row to `features/` as now, then checks each with
`DatasetWriteRules::check` from `ptolemy-core`, which is what a commit runs:
the column types, the geometry type, the domains, the subtype code and the
per-subtype domains. It then evaluates each enabled constraint rule through
`ptolemy-arcade` the way Ptolemy's create route does over stored rows: as an
update, or as an insert for a rule that is not triggered by updates. A rule
triggered only by deletes checks no stored row.

A FeatureSet in such a rule reads the other dataset's extracted rows, which
become that dataset's `main`. Verne answers `First`, `Top`, `Count` and `for`
loops over a whole FeatureSet. Geometry functions, `Filter`,
`FilterBySubtypeCode`, `OrderBy`, `Distinct` and the statistics run as SQL in
PostGIS. When a rule asks for one of those on any row, verne does not check its
rows, the extraction log has a row that says why, and Ptolemy checks them when
the load creates the rule.

Null attributes are written as JSON nulls, since Arcade in Ptolemy raises on a
property a feature does not have, and a missing one would get its subtype's
default.

Each breaking row goes into the report under the rule it breaks, with its
object id and feature id, and into `Sidecar::breaking_rows`. No row is
dropped. `verne load` reads the sidecar and fails before its first request
when `breaking_rows` is not empty, printing every row. The rows are fixed in
ArcGIS and extracted again.

Topology rules are checked by Ptolemy, not by Verne, through a check-only
route: it runs the given rules over the given rows, plus the rows already
stored, and answers with every violation without writing anything. It
accepts a dataset with no rows yet. The route is a Ptolemy change, named
here so the Ptolemy plan can include it. One check has to span more than
one 2 MB body, since a class such as the shoreline exceeds it, and the
Ptolemy plan sets how.

## Order of writes

`Loader::load` in `crates/verne-load/src/lib.rs` creates, per dataset: the
dataset, its schema, its symbology, its domains, the `main` branch and the
features. Subtypes follow in a second loop over all datasets, then
relationship classes, then attachments. The new order:

1. Per dataset: the dataset, domains, schema, symbology, subtypes and the
   `main` branch. The schema names the domain bound to each column, and Ptolemy
   refuses a name with no domain, so the domains go first. Subtypes move into
   this loop. A subtype names only
   domains of its own dataset, which `Loader::create_subtype` already looks
   up by `(dataset, domain)`, so nothing forces them to wait for other
   datasets.
2. The topology check: the source features of every dataset in a topology
   rule, and the rules, go through the check-only route. Each rule that
   fails is dropped from the load, and `verne load` adds its row to the
   extraction's report as not carried, with the rows that break it, and
   prints it.
3. Per dataset: the features.
4. Relationship classes, then attachments, unchanged.
5. Attribute rules, per dataset.
6. The topology rules that passed step 2.

Domains and subtypes go before the features, as the schema does now. The
breaking rows check has already passed, so their commit checks pass too.

Rules go after every feature, for three reasons:

- A calculation rule on insert would recompute values ArcGIS stored.
- Ptolemy's create check runs a rule over every stored row, and a rule that
  reads another dataset reads its `main`, so every dataset has to be loaded
  first for the check to mean what it does on later commits.
- A covered-by or endpoint rule needs the other dataset's id, which exists
  only after step 1 for every dataset.

Step 2 runs before step 3 so that a topology rule Ptolemy would refuse at
step 6 is known before any feature is written.

## Deltas

`Loader::load_incremental` creates nothing, and rules are not re-sent. A
delta's commits run against the rules the full load created.

Every delta commit sets a flag that skips calculation rules, so the values
ArcGIS computed are kept. The flag is reserved for Verne's loader, and the
Ptolemy plan sets how that is enforced. Constraint rules and topology rules
still run.

`verne load` sends the whole delta through the check-only route before the
first batch, with the calculation flag set. Ptolemy runs domains, subtypes,
constraint rules and topology rules over the delta's operations applied to
what each `main` already has, and a FeatureSet query reads the other
dataset's `main`. Batches are committed only when the route reports no
violation. A delta with any violation fails before any batch is written,
and `verne load` adds every violation to the extraction's report and prints
it. This covers an edit ArcGIS saved with a topology error recorded.

A rule added, changed or removed in the source after the full extraction is
not carried, and the delta log has a row for it, as it has for relationship
classes. A delta's `attribute_rules` are the ones the full load created, so the
next delta is compared with those.

## Fidelity report

Geodatabase, in `crates/verne-gdb/src/verdict.rs`:

- One row per attribute rule, `ItemKind::AttributeSchema`, at the class:
  faithful to Ptolemy, approximated with the losses above, or unsupported
  with the reason.
- One row per topology, `ItemKind::DataModel`, listing its classes and
  tolerance, approximated with the topology losses above.
- One row per topology rule: faithful or approximated for a carried rule,
  unsupported with the error, exception or dirty area counts for a rule over
  data that is not clean, and unsupported with the Pro rule name for a kind
  Ptolemy does not check, as in "Must Not Overlap (Line) has no check in
  Ptolemy".
- `DETopology` joins `INTERPRETED_ROOTS` in `crates/verne-gdb/src/scan.rs`,
  so a topology no longer gets the generic "reads no definition" row from
  `verdict::catalog`. The `T_<n>_*` error classes get no dataset row.

Feature service, in `crates/verne-arcgis/src/verdict.rs`, the same rule rows
from `queryDataElements`, plus:

- A service without `supportsQueryDataElements`: one unsupported row: the
  service exposes no attribute rules, so whether the data has any is
  unknown.
- A topology layer: one unsupported row: the service exposes no
  topology rules.

Map service: one unsupported row for both kinds.

Both: a section of breaking rows, one entry per rule with the rows that
break it, as under Breaking rows. `verne load` adds to the same report the
topology rules that failed the check-only route on a full load, and every
violation on a delta.

The extraction log entries follow the report rows, through the existing
`Placed::At("attribute rules of <dataset>")` and `Placed::Left(reason)` in
both adapters' `extract.rs`.

`docs/reference.md` changes in "Geodatabases", where topologies and
attribute rules leave the list of things named and not carried, in "Feature
services", "Extraction" (the new sidecar fields), "Loading" (the order and
the breaking rows failure) and "Deltas" (the calculation flag).

## Test fixtures

`crates/verne-gdb/tests/fixture.py` already patches definitions in
`patch_definitions`: `SUBTYPES` is inserted before
`</typens:DEFeatureClassInfo>` in the `wells` definition, and a stub
`DETopology` item is added with a made-up type GUID. GDAL writes a `DSID`
into each class definition (`ogropenfilegdblayer_write.cpp`) and a `UUID`
into each `GDB_Items` row, so the fixture reads both back from the rows it
patches.

- `ATTRIBUTE_RULES`, inserted after `SUBTYPES` in `wells`, in the element
  order of the sample above:
  - a calculation rule on `depth`, triggers insert and update, enabled,
  - a constraint rule with an `ErrorNumber` and an `ErrorMessage`, which
    the `Alpha` row passes, its script with `<`, `&&`, quotes and line breaks,
  - a validation rule with `Batch` true and no triggers,
  - a batch calculation rule on `well_name`, `Batch` true and no triggers,
  - a calculation rule whose text reads `pads` through
    `FeatureSetByName($datastore, "<pads UUID>")`, the UUID read from the
    `pads` row,
  - a rule calling a function outside the subset,
  - a disabled rule,
  - a constraint rule that counts `pads`, one that needs PostGIS, and one with
    an unreadable `IsEnabled`.
- `SUBTYPES` moves from the text column `status` to an integer column
  `well_type`, since a subtype field is an integer in ArcGIS.
- A second geodatabase, built by the same script with a flag, whose `wells`
  has a row with `depth` outside `depth_range` and a row that breaks the
  constraint rule, so a test can check that both are listed and that the
  load fails before its first request.
- A line class, `pipes`, in the `Water` feature dataset, since the fixture
  has none and three carried rules are line rules.
- `TOPOLOGY` becomes a full `DETopology` with the type GUID
  `{767152D3-ED66-4325-8774-420D46674E07}`, a `TopologyID` of 1,
  `FeatureClassNames` naming `pads` and `pipes`, a `DSID` of its own for each
  class a rule names, and rules whose
  `OriginClassID` and `DestinationClassID` are those classes' `DSID`s:
  `esriTRTAreaNoOverlap` on `pads`, `esriTRTLineNoDangles` on `pipes`,
  `esriTRTLineEndpointCoveredByPoint` from `pipes` to `wells`, and
  `esriTRTLineNoOverlap` on `pipes` as a kind Ptolemy does not check.
- A `T_1_PointErrors` class with the error fields and two rows for the
  dangles rule, one with `IsException` 1, so that rule is not carried and
  the area rule is. An empty `T_1_DirtyAreas` beside it.
- `an_item_geoplumb_cannot_read_is_named_and_nothing_more` in
  `tests/inventory.rs` uses the topology as its unread item. It moves to a
  stub `DEUtilityNetwork` item, written the way the topology stub is now.
- `verify` checks the new layers.

Feature service tests add a `queryDataElements` answer to the mocks in
`crates/verne-arcgis/tests/common/mod.rs`, copied from the Delaware
service's response with its URLs and names replaced, and a service resource
with a topology layer taken from Esri's documented example. The loader's
order, the calculation flag on delta commits, the check-only calls and the failure on breaking
rows are tested against the mock in `crates/verne-load/tests/mock/mod.rs`,
and against a real Ptolemy in `tests/live.rs` in the CI `live-load` job.

## Parts

- [x] geoplumb: `CatalogItem` reads the `GDB_Items` `UUID` column.
- [x] Geodatabase scan: `Definition` reads `DSID` and `AttributeRules`. A
      new `crates/verne-gdb/src/topology.rs` parses `DETopology` and counts
      error rows per rule and dirty areas. The scan maps class ids and
      catalogue UUIDs to tables and gives `T_<n>_*` error classes a role of
      their own.
- [x] Feature service scan: `supportsQueryDataElements`,
      `controllerDatasetLayers`, one `queryDataElements` request for every
      layer, and `catalogID` per layer. `Layer::queryable` is false for a
      topology layer and its sublayers.
- [x] Arcade check: `verne-core` depends on `ptolemy-arcade` and lists, per
      rule, the functions outside the subset and the `FeatureSetByName`
      literals.
- [x] Breaking rows: the extract checks rows against domains, subtypes and
      constraint rules and fills `Sidecar::breaking_rows`.
- [x] Verdicts, breaking rows and log rows in both adapters, as under
      Fidelity report.
- [x] Sidecar: `NewDataset::source_catalog_id`, `NewField::domain`,
      `NewDomain::range_min_date` and `range_max_date`, `NewAttributeRule`,
      `DatasetPlan::attribute_rules`, `NewTopologyRule` with its tolerance
      and source CRS,
      `Sidecar::topology_rules`, `Sidecar::breaking_rows`.
- [x] Loader: fails before its first request on breaking rows, the
      order under Order of writes with the topology check before the
      features, the whole delta through the check-only route before its
      first batch, delta commits set the calculation flag, and failed
      checks added to the report.
- [x] Fixture and tests, as under Test fixtures.
- [x] A row in `docs/reference.md` stating that the REST API does not expose
      topology rules. No service with a topology layer was found to capture a
      `queryDataElements` answer from.
- [x] `docs/reference.md`.
