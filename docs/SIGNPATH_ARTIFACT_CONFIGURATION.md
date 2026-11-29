# SignPath artifact configuration

SignPath does not automatically load artifact configurations from this Git repository. Instead, the project administrator configures the XML in the SignPath web interface (**Project → Artifact Configurations → Edit XML**) so that signing rules live on the SignPath control plane independently of repository commits.

## Prerequisite: Windows PE version metadata (blocker before activation)

The [SignPath Foundation Terms](https://signpath.org/terms) require that all signed binaries carry PE version metadata enforced via file metadata restrictions:

- `ProductName` set to the project name (`Grainy RS`)
- `ProductVersion` set to the same version across all signed binaries in a build (matching `[workspace.package] version` in `Cargo.toml`)

**Current status in this repository:**

- `crates/grainy-app/native/grainy.rc` currently embeds only the application icon (`1 ICON "grainy.ico"`) and does **not** include a `VS_VERSION_INFO` resource.
- `crates/grainy-cli/` currently has no `build.rs` or Windows `.rc` resource file.

Before enabling SignPath signing with the XML below, add Windows `VS_VERSION_INFO` resources to both `grainy-app` (`GrainyRS.exe`) and `grainy-cli` (`grainy-cli.exe`) with:

| PE VersionInfo attribute | `GrainyRS.exe` | `grainy-cli.exe` |
|---|---|---|
| `ProductName` | `Grainy RS` | `Grainy RS` |
| `ProductVersion` | `<workspace version>` (e.g. `0.5.4`) | `<workspace version>` (e.g. `0.5.4`) |
| `FileVersion` | `<workspace version>.0` (e.g. `0.5.4.0`) | `<workspace version>.0` (e.g. `0.5.4.0`) |
| `OriginalFilename` | `GrainyRS.exe` | `grainy-cli.exe` |

## Artifact configuration XML (paste into SignPath)

The GitHub Actions workflow (`.github/workflows/build.yml`) uploads `dist/unsigned` containing `GrainyRS.exe` and `grainy-cli.exe` via `actions/upload-artifact@v4`, which stores the artifact as a ZIP archive with both files at the archive root, and passes the workspace version as the `version` parameter. `vcomp140.dll` is intentionally excluded from the signing artifact so Microsoft's own Authenticode signature remains untouched.

Paste this XML into the SignPath project's default Artifact Configuration (or a named configuration referenced by `vars.SIGNPATH_ARTIFACT_CONFIGURATION_SLUG`):

```xml
<?xml version="1.0" encoding="utf-8"?>
<artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1">
  <parameters>
    <parameter name="version" required="true" />
  </parameters>
  <zip-file>
    <pe-file-set product-name="Grainy RS" product-version="${version}" original-filename="${file.name}">
      <include path="GrainyRS.exe" />
      <include path="grainy-cli.exe" />
      <for-each>
        <authenticode-sign description="Grainy RS" description-url="https://github.com/pastorius9/grainy-rs" />
      </for-each>
    </pe-file-set>
  </zip-file>
</artifact-configuration>
```

## Notes on this configuration

- `<zip-file>` is required because `actions/upload-artifact@v4` packages uploaded files into a ZIP archive.
- `<include path="GrainyRS.exe" />` and `<include path="grainy-cli.exe" />` each default to `min-matches="1"` and `max-matches="1"`, so SignPath requires both binaries to be present and refuses to sign any other file.
- `product-name="Grainy RS"`, `product-version="${version}"`, and `original-filename="${file.name}"` enforce the SignPath Foundation PE metadata requirement against the `version` parameter passed by `.github/workflows/build.yml`.
- `<authenticode-sign>` signs with SHA-256 (default) and sets the Authenticode description and URL shown in Windows UAC / SmartScreen details.
- For reference documentation, see <https://docs.signpath.io/artifact-configuration/syntax> and <https://docs.signpath.io/artifact-configuration/reference>.
