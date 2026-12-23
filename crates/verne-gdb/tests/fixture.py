"""Build the geodatabase the tests read.

Run by the test harness, never at build time. Needs the GDAL python bindings
(python3-gdal); no network. Everything here is written with the same open
driver verne reads with, so a fixture cannot claim more than the driver does.

Relationships are added in a session of their own: on GDAL 3.8 OpenFileGDB
refuses AddRelationship while the geodatabase it has just created is still
open, and returns False rather than raising. Every call that answers with a
bool is checked here, so a fixture that did not come out whole fails at the
call that failed and not in a test three files away.

With --breaking-rows, wells also has a row outside depth_range and a row that
breaks the "Depth limit" constraint rule. With --many-to-many, wells and crews
are related through the mapping table wells_crews. With --parcel-fabric, the
feature dataset County has a parcel fabric.

usage: python3 fixture.py <path-to-create.gdb> [--breaking-rows] [--many-to-many]
       [--parcel-fabric]
"""

import os
import shutil
import sys
from xml.sax.saxutils import escape

from osgeo import gdal, ogr, osr

gdal.UseExceptions()


def build(path, breaking_rows, many_to_many, parcel_fabric):
    if os.path.exists(path):
        shutil.rmtree(path)

    driver = gdal.GetDriverByName("OpenFileGDB")
    ds = driver.Create(path, 0, 0, 0, gdal.GDT_Unknown)
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(4326)

    wells = ds.CreateLayer("wells", srs, ogr.wkbPoint)
    name = ogr.FieldDefn("well_name", ogr.OFTString)
    name.SetAlternativeName("Well name")
    wells.CreateField(name)
    wells.CreateField(ogr.FieldDefn("depth", ogr.OFTInteger))
    wells.CreateField(ogr.FieldDefn("status", ogr.OFTString))
    wells.CreateField(ogr.FieldDefn("logo", ogr.OFTBinary))
    # a subtype field is an integer in every geodatabase ArcGIS writes
    wells.CreateField(ogr.FieldDefn("well_type", ogr.OFTInteger))
    wells.CreateField(ogr.FieldDefn("drilled", ogr.OFTDateTime))

    rows = [("Alpha", 120, "POINT (1 2)")]
    if breaking_rows:
        rows += [("Bravo", 9000, "POINT (3 4)"), (FORBIDDEN_NAME, 80, "POINT (5 6)")]
    for well_name, depth, point in rows:
        feature = ogr.Feature(wells.GetLayerDefn())
        feature.SetField("well_name", well_name)
        feature.SetField("depth", depth)
        feature.SetField("status", "A")
        feature.SetField("well_type", 1)
        if well_name == "Alpha":
            feature.SetField("drilled", "2024/05/01 10:20:30")
        feature.SetGeometry(ogr.CreateGeometryFromWkt(point))
        wells.CreateFeature(feature)

    # a feature dataset, which is the geodatabase's grouping of classes
    water = ["FEATURE_DATASET=Water"]
    pads = ds.CreateLayer("pads", srs, ogr.wkbPolygon, options=water)
    pad = ogr.Feature(pads.GetLayerDefn())
    pad.SetGeometry(ogr.CreateGeometryFromWkt("POLYGON ((0 0,0 1,1 1,1 0,0 0))"))
    pads.CreateFeature(pad)
    pipes = ds.CreateLayer("pipes", srs, ogr.wkbLineString, options=water)
    pipe = ogr.Feature(pipes.GetLayerDefn())
    pipe.SetGeometry(ogr.CreateGeometryFromWkt("LINESTRING (1 2,2 2)"))
    pipes.CreateFeature(pipe)

    add_topology_errors(ds, srs)

    # an annotation class is an ordinary polygon layer until its definition
    # says otherwise, which is patched in below
    ds.CreateLayer("well_labels", srs, ogr.wkbPolygon)

    # a projected class, which is what most Esri data is. Its coordinates are
    # metres, and ptolemy reads whatever it is committed as degrees, so this is
    # the layer that proves an extraction transforms rather than passes through.
    # Easting 500000 is the central meridian of UTM zone 19, which is -69.
    utm = osr.SpatialReference()
    utm.ImportFromEPSG(26919)
    plots = ds.CreateLayer("plots", utm, ogr.wkbPoint)
    plots.CreateField(ogr.FieldDefn("plot_id", ogr.OFTInteger))
    plot = ogr.Feature(plots.GetLayerDefn())
    plot.SetField("plot_id", 1)
    plot.SetGeometry(ogr.CreateGeometryFromWkt("POINT (500000 5150000)"))
    plots.CreateFeature(plot)

    # a compound reference, NAD83 horizontal with NAVD88 height, which comes
    # back from OpenFileGDB with no authority code at all. This is what real
    # hydrography carries, and the layer that proves the original travels with
    # its WKT definition when no single EPSG code names it.
    compound = osr.SpatialReference()
    compound.SetFromUserInput("EPSG:4269+5703")
    gauges = ds.CreateLayer("gauges", compound, ogr.wkbPoint25D)
    gauges.CreateField(ogr.FieldDefn("gauge_id", ogr.OFTInteger))
    gauge = ogr.Feature(gauges.GetLayerDefn())
    gauge.SetField("gauge_id", 1)
    gauge.SetGeometry(ogr.CreateGeometryFromWkt("POINT Z (-69.1 46.5 12.5)"))
    gauges.CreateFeature(gauge)

    # a class with geometry and no spatial reference at all, which cannot be
    # transformed and must not be sent
    stray = ds.CreateLayer("stray_points", None, ogr.wkbPoint)
    stray.CreateField(ogr.FieldDefn("note", ogr.OFTString))
    lost = ogr.Feature(stray.GetLayerDefn())
    lost.SetField("note", "no reference")
    lost.SetGeometry(ogr.CreateGeometryFromWkt("POINT (7 8)"))
    stray.CreateFeature(lost)

    inspections = ds.CreateLayer("inspections", None, ogr.wkbNone)
    inspections.CreateField(ogr.FieldDefn("well_id", ogr.OFTInteger))
    inspections.CreateField(ogr.FieldDefn("note", ogr.OFTString))
    # a second table bound to the same domain: one domain in the geodatabase
    # becomes one per dataset in ptolemy
    inspections.CreateField(ogr.FieldDefn("status", ogr.OFTString))

    coded = ogr.CreateCodedFieldDomain(
        "status_codes",
        "well status",
        ogr.OFTString,
        ogr.OFSTNone,
        {"A": "Active", "P": "Plugged"},
    )
    ok(ds.AddFieldDomain(coded), "add the status_codes domain")
    drilled = ogr.CreateRangeFieldDomain(
        "depth_range", "drilled depth", ogr.OFTInteger, ogr.OFSTNone, 0, True, 5000, True
    )
    ok(ds.AddFieldDomain(drilled), "add the depth_range domain")

    for layer_name, field_name, domain_name in (
        ("wells", "status", "status_codes"),
        ("wells", "depth", "depth_range"),
        ("inspections", "status", "status_codes"),
    ):
        layer = ds.GetLayerByName(layer_name)
        index = layer.GetLayerDefn().GetFieldIndex(field_name)
        current = layer.GetLayerDefn().GetFieldDefn(index)
        altered = ogr.FieldDefn(current.GetName(), current.GetType())
        altered.SetDomainName(domain_name)
        layer.AlterFieldDefn(index, altered, ogr.ALTER_DOMAIN_FLAG)

    attach = ds.CreateLayer("wells__ATTACH", None, ogr.wkbNone)
    attach.CreateField(ogr.FieldDefn("REL_OBJECTID", ogr.OFTInteger))
    attach.CreateField(ogr.FieldDefn("CONTENT_TYPE", ogr.OFTString))
    attach.CreateField(ogr.FieldDefn("ATT_NAME", ogr.OFTString))
    attach.CreateField(ogr.FieldDefn("DATA_SIZE", ogr.OFTInteger))
    attach.CreateField(ogr.FieldDefn("DATA", ogr.OFTBinary))
    photo = ogr.Feature(attach.GetLayerDefn())
    photo.SetField("REL_OBJECTID", 1)
    photo.SetField("CONTENT_TYPE", "image/png")
    photo.SetField("ATT_NAME", "photo.png")
    photo.SetField("DATA_SIZE", 4)
    photo.SetFieldBinaryFromHexString("DATA", "89504E47")
    attach.CreateFeature(photo)

    # a blob table with no relationship pointing at it, which happens when a
    # class is deleted and its attachments are left behind
    orphan = ds.CreateLayer("pads__ATTACH", None, ogr.wkbNone)
    orphan.CreateField(ogr.FieldDefn("REL_OBJECTID", ogr.OFTInteger))
    orphan.CreateField(ogr.FieldDefn("DATA", ogr.OFTBinary))

    ds = None

    add_relationships(path)
    if many_to_many:
        add_many_to_many(path)
    if parcel_fabric:
        add_parcel_fabric(path)
    patch_definitions(path)
    verify(path)


def add_topology_errors(ds, srs):
    ds.CreateLayer("T_1_DirtyAreas", srs, ogr.wkbPolygon)
    errors = ds.CreateLayer("T_1_PointErrors", srs, ogr.wkbPoint)
    for name in (
        "OriginClassID",
        "OriginID",
        "DestClassID",
        "DestID",
        "TopoRuleType",
        "TopoRuleID",
        "IsException",
    ):
        errors.CreateField(ogr.FieldDefn(name, ogr.OFTInteger))
    for is_exception in (0, 1):
        dangle = ogr.Feature(errors.GetLayerDefn())
        dangle.SetField("OriginID", 1)
        dangle.SetField("TopoRuleType", 21)
        dangle.SetField("TopoRuleID", DANGLES_RULE_ID)
        dangle.SetField("IsException", is_exception)
        dangle.SetGeometry(ogr.CreateGeometryFromWkt("POINT (2 2)"))
        errors.CreateFeature(dangle)


def ok(result, what):
    """GDAL answers these with a bool, and UseExceptions does not turn a False
    into an exception, so an unchecked call fails silently."""
    if not result:
        raise SystemExit(f"fixture: GDAL would not {what}: {gdal.GetLastErrorMsg()}")


def add_relationships(path):
    ds = gdal.OpenEx(path, gdal.OF_VECTOR | gdal.OF_UPDATE)

    inspected = gdal.Relationship(
        "wells_inspections", "wells", "inspections", gdal.GRC_ONE_TO_MANY
    )
    inspected.SetLeftTableFields(["OBJECTID"])
    inspected.SetRightTableFields(["well_id"])
    inspected.SetForwardPathLabel("has inspections")
    inspected.SetBackwardPathLabel("inspected well")
    inspected.SetType(gdal.GRT_COMPOSITE)
    ok(ds.AddRelationship(inspected), "add the wells_inspections relationship")

    media = gdal.Relationship(
        "wells_attach", "wells", "wells__ATTACH", gdal.GRC_ONE_TO_MANY
    )
    media.SetLeftTableFields(["OBJECTID"])
    media.SetRightTableFields(["REL_OBJECTID"])
    media.SetRelatedTableType("media")
    ok(ds.AddRelationship(media), "add the wells_attach relationship")

    ds = None


def add_many_to_many(path):
    ds = gdal.OpenEx(path, gdal.OF_VECTOR | gdal.OF_UPDATE)
    crews = ds.CreateLayer("crews", None, ogr.wkbNone)
    crews.CreateField(ogr.FieldDefn("crew_code", ogr.OFTString))
    crew = ogr.Feature(crews.GetLayerDefn())
    crew.SetField("crew_code", "C-7")
    crews.CreateFeature(crew)
    # GDAL writes the relationship and not its mapping table
    pairs = ds.CreateLayer("wells_crews", None, ogr.wkbNone)
    pairs.CreateField(ogr.FieldDefn("well_ref", ogr.OFTInteger))
    pairs.CreateField(ogr.FieldDefn("crew_ref", ogr.OFTString))
    pair = ogr.Feature(pairs.GetLayerDefn())
    pair.SetField("well_ref", 1)
    pair.SetField("crew_ref", "C-7")
    pairs.CreateFeature(pair)
    ds = None

    ds = gdal.OpenEx(path, gdal.OF_VECTOR | gdal.OF_UPDATE)
    worked = gdal.Relationship("wells_crews", "wells", "crews", gdal.GRC_MANY_TO_MANY)
    worked.SetMappingTableName("wells_crews")
    worked.SetLeftTableFields(["OBJECTID"])
    worked.SetRightTableFields(["crew_code"])
    worked.SetLeftMappingTableFields(["well_ref"])
    worked.SetRightMappingTableFields(["crew_ref"])
    ok(ds.AddRelationship(worked), "add the wells_crews relationship")
    ds = None


PLAT_12 = "{6F1C2B7A-0D3E-4A55-9C41-2B8E7D90A112}"
PLAT_30 = "{A94E5D10-7B62-4C1F-8E03-51D6C7F2B330}"

# names from the layer templates in github.com/Esri/parcel-fabric-pro-addins,
# types and aliases from "Parcel fabric data model" in the ArcGIS Pro help
RECORD_FIELDS = [
    ("CreatedByRecord", "Created By Record", ogr.OFTString),
    ("RetiredByRecord", "Retired By Record", ogr.OFTString),
]
LINE_FIELDS = RECORD_FIELDS + [
    ("Direction", None, ogr.OFTReal),
    ("Distance", None, ogr.OFTReal),
    ("Radius", None, ogr.OFTReal),
    ("ArcLength", "Arc Length", ogr.OFTReal),
    ("Radius2", None, ogr.OFTReal),
    ("COGOType", "COGO Type", ogr.OFTInteger),
    ("IsCOGOGround", "Is COGO Ground", ogr.OFTInteger),
    ("Rotation", None, ogr.OFTReal),
    ("Scale", None, ogr.OFTReal),
    ("DirectionAccuracy", "Direction Accuracy", ogr.OFTReal),
    ("DistanceAccuracy", "Distance Accuracy", ogr.OFTReal),
]


def add_parcel_fabric(path):
    ds = gdal.OpenEx(path, gdal.OF_VECTOR | gdal.OF_UPDATE)
    utm = osr.SpatialReference()
    utm.ImportFromEPSG(26919)

    def add_class(name, geometry_type, fields, rows):
        layer = ds.CreateLayer(
            name, utm, geometry_type, options=["FEATURE_DATASET=County"]
        )
        for field_name, alias, field_type in fields:
            field = ogr.FieldDefn(field_name, field_type)
            if field_name in ("GlobalID", "CreatedByRecord", "RetiredByRecord"):
                field.SetSubType(ogr.OFSTUUID)
            if alias:
                field.SetAlternativeName(alias)
            layer.CreateField(field)
        for wkt, values in rows:
            feature = ogr.Feature(layer.GetLayerDefn())
            for field_name, value in values.items():
                feature.SetField(field_name, value)
            feature.SetGeometry(ogr.CreateGeometryFromWkt(wkt))
            layer.CreateFeature(feature)

    lot = "((500000 5150000,500000 5150100,500100 5150100,500100 5150000,500000 5150000))"
    add_class(
        "ParcelFabric_Records",
        ogr.wkbMultiPolygon,
        [("Name", None, ogr.OFTString), ("GlobalID", None, ogr.OFTString)],
        [
            (f"MULTIPOLYGON ({lot})", {"Name": "Plat 12", "GlobalID": PLAT_12}),
            (f"MULTIPOLYGON ({lot})", {"Name": "Plat 30", "GlobalID": PLAT_30}),
        ],
    )
    add_class(
        "Lot",
        ogr.wkbMultiSurface,
        [("Name", None, ogr.OFTString)] + RECORD_FIELDS,
        [
            (
                f"MULTIPOLYGON ({lot})",
                {
                    "Name": "7",
                    "CreatedByRecord": PLAT_12,
                    "RetiredByRecord": PLAT_30,
                },
            ),
            (
                "CURVEPOLYGON (COMPOUNDCURVE ("
                "(499950 5150150,499950 5150100,500000 5150100),"
                "CIRCULARSTRING (500000 5150100,499985.3553391 5150135.3553391,"
                "499950 5150150)))",
                {"Name": "8", "CreatedByRecord": PLAT_12},
            ),
        ],
    )
    ground = {"CreatedByRecord": PLAT_12, "IsCOGOGround": 1, "Scale": 0.9996}
    add_class(
        "Lot_Lines",
        ogr.wkbMultiCurve,
        LINE_FIELDS,
        [
            (
                "LINESTRING (500000 5150000,500000 5150100)",
                {**ground, "Direction": 0.0, "Distance": 100.04},
            ),
            # ArcGIS stores the radius of a curve to the left as a negative
            # number and leaves Distance null on every circular arc
            (
                "CIRCULARSTRING (500000 5150100,499985.3553391 5150135.3553391,"
                "499950 5150150)",
                {
                    **ground,
                    "Direction": 315.0,
                    "Radius": -50.02,
                    "ArcLength": 78.5712,
                },
            ),
        ],
    )
    ds = None


# Esri does not document what a fabric's definition has beyond the elements
# every dataset has, and Describe gives the type name DEParcelDataset
PARCEL_FABRIC = (
    '<?xml version="1.0" encoding="UTF-8"?>'
    '<typens:DEParcelDataset xmlns:typens="http://www.esri.com/schemas/ArcGIS/10.8">'
    "<CatalogPath>\\County\\ParcelFabric</CatalogPath>"
    "<Name>ParcelFabric</Name><DatasetType>esriDTParcelDataset</DatasetType>"
    "</typens:DEParcelDataset>"
)


# GDAL cannot write Esri subtypes, an annotation class or a topology, and it
# does not read what it cannot write. What it does do is hand back the
# definition blob whole, so these are written into the catalogue by hand, to
# Esri's geodatabase XML schema, and read back through the driver like any
# other definition.
SUBTYPES = """  <SubtypeFieldName>well_type</SubtypeFieldName>
  <DefaultSubtypeCode>1</DefaultSubtypeCode>
  <Subtypes xsi:type="typens:ArrayOfSubtype">
    <Subtype xsi:type="typens:Subtype">
      <SubtypeName>Active well</SubtypeName>
      <SubtypeCode>1</SubtypeCode>
      <FieldInfos xsi:type="typens:ArrayOfSubtypeFieldInfo">
        <SubtypeFieldInfo xsi:type="typens:SubtypeFieldInfo">
          <FieldName>depth</FieldName>
          <DomainName>depth_range</DomainName>
          <DefaultValue xsi:type="xs:int">100</DefaultValue>
        </SubtypeFieldInfo>
      </FieldInfos>
    </Subtype>
    <Subtype xsi:type="typens:Subtype">
      <SubtypeName>Plugged well</SubtypeName>
      <SubtypeCode>2</SubtypeCode>
    </Subtype>
  </Subtypes>
"""

METADATA = (
    "<metadata><dataIdInfo><idAbs>The wells of the fixture</idAbs>"
    "</dataIdInfo></metadata>"
)

FORBIDDEN_NAME = 'Dry & "<empty>"'

DEPTH_LIMIT = """// name & depth
var name = $feature.well_name;
if ($feature.depth < 100000   && name != 'Dry & "<empty>"') {
    return true;
}
return { "errorMessage": "refused: " + name };
"""


def attribute_rule(number, name, kind, script, **changes):
    values = {
        "ID": number,
        "Name": name,
        "Type": f"esriART{kind}",
        "EvaluationOrder": number,
        "FieldName": "",
        "SubtypeCode": -1,
        "Description": "",
        "ErrorNumber": -1,
        "ErrorMessage": "",
        "UserEditable": "true",
        "IsEnabled": "true",
        "ReferencesExternalService": "false",
        "ExcludeFromClientEvaluation": "false",
        "ScriptExpression": script,
        "TriggeringEvents": ["Insert", "Update"],
        "Category": 2147483647,
        "Severity": -1,
        "Tags": "",
        "Batch": "false",
        "RequiredGeodatabaseClientVersion": "12.3",
        "CreationTime": "2021-05-20T11:37:56",
    }
    values.update(changes)
    values["TriggeringEvents"] = "".join(
        f"<String>esriARTE{event}</String>" for event in values["TriggeringEvents"]
    )
    parts = []
    for element, value in values.items():
        if element == "TriggeringEvents":
            parts.append(
                f"<TriggeringEvents xsi:type='typens:ArrayOfString'>{value}</TriggeringEvents>"
            )
            continue
        text = escape(str(value), {'"': "&quot;"})
        parts.append(f"<{element}>{text}</{element}>")
    return f"<AttributeRule xsi:type='typens:AttributeRule'>{''.join(parts)}</AttributeRule>"


def attribute_rules(pads_uuid):
    batch = {"Batch": "true", "TriggeringEvents": []}
    rules = [
        attribute_rule(
            1, "Round depth", "Calculation", "Round($feature.depth)", FieldName="depth"
        ),
        attribute_rule(
            2,
            "Depth limit",
            "Constraint",
            DEPTH_LIMIT,
            ErrorNumber=1001,
            ErrorMessage="too deep & <dry>",
        ),
        attribute_rule(
            3,
            "Depth review",
            "Validation",
            "$feature.depth > 0",
            ErrorMessage="no depth",
            Severity=2,
            **batch,
        ),
        attribute_rule(
            4,
            "Upper names",
            "Calculation",
            "Upper($feature.well_name)",
            FieldName="well_name",
            Tags="names",
            ExcludeFromClientEvaluation="true",
            **batch,
        ),
        attribute_rule(
            5,
            "Pads around",
            "Calculation",
            f"""Count(FeatureSetByName($datastore, "{pads_uuid}"))""",
            FieldName="depth",
            TriggeringEvents=["Insert"],
            SubtypeCode=1,
        ),
        attribute_rule(
            6,
            "Next number",
            "Calculation",
            "NextSequenceValue('wells')",
            FieldName="depth",
        ),
        attribute_rule(
            7,
            "Switched off",
            "Constraint",
            "false",
            ErrorMessage="never passes",
            IsEnabled="false",
        ),
        attribute_rule(
            8,
            "Needs a pad",
            "Constraint",
            f"""Count(FeatureSetByName($datastore, "{pads_uuid}")) == 1 && Count($featureSet) < 3""",
            ErrorMessage="no pad",
            TriggeringEvents=["Insert"],
        ),
        attribute_rule(
            9,
            "Large buffer",
            "Constraint",
            "Area(Buffer($feature, 1)) > 3",
            ErrorMessage="small buffer",
        ),
        attribute_rule(
            10, "Unreadable", "Calculation", "1", FieldName="depth", IsEnabled="maybe"
        ),
        attribute_rule(
            11,
            "Inspection count",
            "Calculation",
            "Count(FeatureSetByRelationshipName($feature, 'wells_inspections'))",
            FieldName="depth",
        ),
        attribute_rule(
            12,
            "Photo count",
            "Calculation",
            "Count(FeatureSetByRelationshipName($feature, 'wells_attach'))",
            FieldName="depth",
        ),
    ]
    return (
        "<AttributeRules xsi:type='typens:ArrayOfAttributeRule'>"
        + "".join(rules)
        + "</AttributeRules>"
    )


TOPOLOGY_TYPE = "{767152D3-ED66-4325-8774-420D46674E07}"
DANGLES_RULE_ID = 2


def topology(class_ids):
    rules = [
        (1, "esriTRTAreaNoOverlap", "pads", "pads"),
        (DANGLES_RULE_ID, "esriTRTLineNoDangles", "pipes", "pipes"),
        (3, "esriTRTLineEndpointCoveredByPoint", "pipes", "wells"),
        (4, "esriTRTLineNoOverlap", "pipes", "pipes"),
        (5, "esriTRTAreaNoGaps", "well_labels", "well_labels"),
    ]
    listed = "".join(
        "<TopologyRule xsi:type='typens:TopologyRule'>"
        f"<HelpString></HelpString><RuleID>{rule_id}</RuleID><Name></Name>"
        f"<TopologyRuleType>{kind}</TopologyRuleType>"
        f"<OriginClassID>{class_ids[origin]}</OriginClassID>"
        f"<DestinationClassID>{class_ids[destination]}</DestinationClassID>"
        "<TriggerErrorEvents>false</TriggerErrorEvents>"
        "<AllOriginSubtypes>true</AllOriginSubtypes>"
        "<AllDestinationSubtypes>true</AllDestinationSubtypes>"
        "</TopologyRule>"
        for rule_id, kind, origin, destination in rules
    )
    return (
        '<?xml version="1.0" encoding="UTF-8"?>'
        "<typens:DETopology xsi:type='typens:DETopology'"
        ' xmlns:typens="http://www.esri.com/schemas/ArcGIS/10.8"'
        ' xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">'
        "<CatalogPath>\\Water\\Water_Topology</CatalogPath>"
        "<Name>Water_Topology</Name><DatasetType>esriDTTopology</DatasetType>"
        "<ClusterTolerance>0.001</ClusterTolerance>"
        "<FeatureClassNames xsi:type='typens:Names'>"
        "<Name>pads</Name><Name>pipes</Name></FeatureClassNames>"
        f"<TopologyRules xsi:type='typens:ArrayOfTopologyRule'>{listed}</TopologyRules>"
        "<TopologyID>1</TopologyID></typens:DETopology>"
    )


UTILITY_NETWORK = (
    '<?xml version="1.0" encoding="UTF-8"?>'
    '<typens:DEUtilityNetwork xmlns:typens="http://www.esri.com/schemas/ArcGIS/10.8">'
    "<Name>Water_Network</Name><DatasetType>esriDTUtilityNetwork</DatasetType>"
    "</typens:DEUtilityNetwork>"
)


def patch_definitions(path):
    ds = gdal.OpenEx(
        path, gdal.OF_VECTOR | gdal.OF_UPDATE, open_options=["LIST_ALL_TABLES=YES"]
    )
    items = ds.GetLayerByName("GDB_Items")
    end = "</typens:DEFeatureClassInfo>"
    # GDAL gives most classes the same DSID, and ArcGIS gives each its own
    class_ids = {"wells": 101, "pads": 102, "pipes": 103}
    for item in items:
        definition = item.GetField("Definition") or ""
        name = item.GetField("Name")
        if "DEFeatureClassInfo" not in definition:
            continue
        before, rest = definition.split("<DSID>")
        class_id, after = rest.split("</DSID>")
        if name in class_ids:
            own = f"{before}<DSID>{class_ids[name]}</DSID>{after}"
            item.SetField("Definition", own)
            items.SetFeature(item)
        else:
            class_ids[name] = class_id
    # GDAL gives an item a new UUID when it writes it
    items.ResetReading()
    uuids = {item.GetField("Name"): item.GetField("UUID") for item in items}
    items.ResetReading()
    for item in items:
        name = item.GetField("Name")
        definition = item.GetField("Definition")
        if not definition:
            continue
        if name == "wells":
            added = SUBTYPES + attribute_rules(uuids["pads"])
            item.SetField("Definition", definition.replace(end, added + end))
            item.SetField("Documentation", METADATA)
            items.SetFeature(item)
        elif name == "well_labels":
            item.SetField(
                "Definition",
                definition.replace(
                    "<FeatureType>esriFTSimple</FeatureType>",
                    "<FeatureType>esriFTAnnotation</FeatureType>",
                ),
            )
            items.SetFeature(item)

    add_item(items, "Water_Topology", TOPOLOGY_TYPE, topology(class_ids))
    # verne reads the kind from the definition, so any well-formed GUID does here
    any_type = "{B7E2E7A5-1C1D-4E3C-9D8B-3A5A6E7C8D90}"
    add_item(items, "Water_Network", any_type, UTILITY_NETWORK)
    if "Lot_Lines" in uuids:
        add_item(items, "ParcelFabric", any_type, PARCEL_FABRIC)
    ds = None


def add_item(items, name, type_uuid, definition):
    item = ogr.Feature(items.GetLayerDefn())
    item.SetField("Name", name)
    item.SetField("Type", type_uuid)
    item.SetField("Definition", definition)
    items.CreateFeature(item)


def verify(path):
    """What the tests read back, checked here so a fixture that came out short
    says so itself."""
    ds = gdal.OpenEx(path, gdal.OF_VECTOR, open_options=["LIST_ALL_TABLES=YES"])
    expected = {
        "layers": [
            "wells",
            "pads",
            "pipes",
            "T_1_DirtyAreas",
            "T_1_PointErrors",
            "well_labels",
            "plots",
            "stray_points",
            "inspections",
            "wells__ATTACH",
            "pads__ATTACH",
        ],
        "domains": ["status_codes", "depth_range"],
        "relationships": ["wells_inspections", "wells_attach"],
    }
    found = {
        "layers": [ds.GetLayer(i).GetName() for i in range(ds.GetLayerCount())],
        "domains": list(ds.GetFieldDomainNames() or []),
        "relationships": list(ds.GetRelationshipNames() or []),
    }
    for what, names in expected.items():
        missing = [name for name in names if name not in found[what]]
        if missing:
            raise SystemExit(
                f"fixture: {path} is missing {what} {missing}; "
                f"GDAL {gdal.__version__} gave {found[what]}"
            )
    ds = None


if __name__ == "__main__":
    build(
        sys.argv[1],
        breaking_rows="--breaking-rows" in sys.argv[2:],
        many_to_many="--many-to-many" in sys.argv[2:],
        parcel_fabric="--parcel-fabric" in sys.argv[2:],
    )
