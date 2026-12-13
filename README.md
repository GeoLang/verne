# Verne

[![CI](https://github.com/GeoLang/verne/actions/workflows/ci.yml/badge.svg)](https://github.com/GeoLang/verne/actions)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](LICENSE)

Verne inventories KML and KMZ files, Esri file geodatabases, and ArcGIS
feature and map services. Its report shows what GeoLang can carry over and
where fidelity is lost. Extraction covers supported data in file geodatabases
and ArcGIS services. KML/KMZ support covers inspection. The loader writes to
Ptolemy and leaves the source intact.

## Usage

From a checkout, install the CLI and inspect a KML file with one placemark.
The build uses CMake for libjpeg-turbo through Geoplumb's file geodatabase reader.

```sh
cargo install --path crates/verne-cli
cat > sites.kml <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<kml xmlns="http://www.opengis.net/kml/2.2"><Placemark><name>Monte Carlo</name>
<Point><coordinates>7.4264,43.7397,0</coordinates></Point></Placemark></kml>
EOF
verne inspect sites.kml
```

The report lists one point placemark with a `faithful` verdict.

See [usage and build requirements](docs/reference.md#usage).

## Documentation

- [Fidelity verdicts](docs/reference.md#verdicts) and [supported sources](docs/reference.md#scope)
- [ArcGIS services](docs/reference.md#feature-services) and [delta runs](docs/reference.md#deltas)
- [Extraction](docs/reference.md#extraction) and [loading into Ptolemy](docs/reference.md#loading)
- [GitHub Pages](https://geolang.github.io/verne/)

## License

AGPL-3.0-or-later, see [LICENSE](LICENSE).

Copyright (C) 2026 Grok Image Compression Inc.
