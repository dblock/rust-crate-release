//! Reads a container image file in `docker save` format and builds the OCI documents that
//! describe it.
//!
//! The file is a tar archive, optionally compressed with gzip, whose `manifest.json` lists one
//! image: its configuration file and its layer files. Every layer's digest is checked against the
//! `diff_ids` in the configuration, and the configuration's own digest against its file name when
//! the name is one, so the registry gets the image the file describes and no other. Layers are
//! compressed with gzip for the registry, deterministically, so the same file always gives the
//! same manifest.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

const CONFIG_TYPE: &str = "application/vnd.oci.image.config.v1+json";
const LAYER_TYPE: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
/// The media type of an image manifest.
pub const MANIFEST_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
/// The media type of an image index, a manifest list in Docker's words.
pub const INDEX_TYPE: &str = "application/vnd.oci.image.index.v1+json";
/// The most bytes an image file may hold once uncompressed, so a small file can't fill memory.
pub(super) const LIMIT: u64 = 2 * 1024 * 1024 * 1024;

/// The `sha256:<hex>` digest of `bytes`.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// A blob that a registry stores by digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    pub media_type: &'static str,
    pub digest: String,
    pub bytes: Vec<u8>,
}

impl Blob {
    fn new(media_type: &'static str, bytes: Vec<u8>) -> Self {
        Self {
            media_type,
            digest: digest(&bytes),
            bytes,
        }
    }

    fn descriptor(&self) -> Value {
        json!({"mediaType": self.media_type, "digest": self.digest, "size": self.bytes.len()})
    }
}

/// A JSON document that a registry stores under a reference, such as a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub media_type: &'static str,
    pub digest: String,
    pub bytes: Vec<u8>,
}

impl Document {
    fn new(media_type: &'static str, value: &Value) -> Result<Self> {
        let bytes = serde_json::to_vec(value)?;
        Ok(Self {
            media_type,
            digest: digest(&bytes),
            bytes,
        })
    }
}

/// An image read from an image file.
#[derive(Clone, Debug)]
pub struct Image {
    pub config: Blob,
    pub layers: Vec<Blob>,
    pub os: String,
    pub architecture: String,
    pub variant: Option<String>,
}

impl Image {
    /// The image manifest that names the configuration and layers.
    ///
    /// # Errors
    ///
    /// Returns an error when the manifest can't be serialized.
    pub fn manifest(&self) -> Result<Document> {
        Document::new(
            MANIFEST_TYPE,
            &json!({
                "schemaVersion": 2,
                "mediaType": MANIFEST_TYPE,
                "config": self.config.descriptor(),
                "layers": self.layers.iter().map(Blob::descriptor).collect::<Vec<_>>(),
            }),
        )
    }

    /// The blobs the registry must hold before it accepts the manifest.
    pub fn blobs(&self) -> impl Iterator<Item = &Blob> {
        std::iter::once(&self.config).chain(&self.layers)
    }

    fn platform(&self) -> Value {
        let mut platform = json!({"os": self.os, "architecture": self.architecture});
        if let Some(variant) = &self.variant {
            platform["variant"] = json!(variant);
        }
        platform
    }
}

/// The index of `images`, one manifest per platform, in a fixed order.
///
/// # Errors
///
/// Returns an error when two images have one platform, or the index can't be serialized.
pub fn index(images: &[Image]) -> Result<Document> {
    let mut entries = BTreeMap::new();
    for image in images {
        let manifest = image.manifest()?;
        let entry = json!({
            "mediaType": MANIFEST_TYPE,
            "digest": manifest.digest,
            "size": manifest.bytes.len(),
            "platform": image.platform(),
        });
        let key = image.platform().to_string();
        if entries.insert(key.clone(), entry).is_some() {
            return Err(Error::invalid(format!(
                "two container images are for the platform {key}"
            )));
        }
    }
    Document::new(
        INDEX_TYPE,
        &json!({
            "schemaVersion": 2,
            "mediaType": INDEX_TYPE,
            "manifests": entries.into_values().collect::<Vec<_>>(),
        }),
    )
}

/// Reads the image in `file`.
///
/// # Errors
///
/// Returns an error when the file isn't an archive, doesn't list exactly one image, lacks a file
/// it lists, or holds a layer whose digest isn't the one the configuration gives.
pub fn read(file: &[u8]) -> Result<Image> {
    let files = entries(file, LIMIT)?;
    let get = |name: &str| {
        files
            .get(name.trim_start_matches("./"))
            .ok_or_else(|| Error::invalid(format!("the image file holds no {name}")))
    };
    let listed: Value = serde_json::from_slice(get("manifest.json")?)
        .map_err(|error| Error::invalid(format!("manifest.json is not JSON: {error}")))?;
    let [image] = listed.as_array().map(Vec::as_slice).unwrap_or_default() else {
        return Err(Error::invalid(
            "manifest.json doesn't list exactly one image",
        ));
    };
    let config_name = image["Config"]
        .as_str()
        .ok_or_else(|| Error::invalid("manifest.json names no configuration file"))?;
    let config_bytes = get(config_name)?;
    // A name that holds a digest, as `<hex>.json` of `docker save` and `blobs/sha256/<hex>` of an
    // OCI layout do, must match the file.
    let name_digest = config_name
        .strip_prefix("blobs/sha256/")
        .or_else(|| config_name.strip_suffix(".json"))
        .filter(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if let Some(id) = name_digest
        && digest(config_bytes) != format!("sha256:{}", id.to_ascii_lowercase())
    {
        return Err(Error::invalid(format!(
            "the configuration {config_name} has another digest than its name"
        )));
    }
    let config: Value = serde_json::from_slice(config_bytes)
        .map_err(|error| Error::invalid(format!("{config_name} is not JSON: {error}")))?;
    let field = |name: &str| config[name].as_str().map(str::to_owned);
    let (Some(os), Some(architecture)) = (field("os"), field("architecture")) else {
        return Err(Error::invalid(format!(
            "{config_name} names no operating system or architecture"
        )));
    };
    let names: Vec<&str> = image["Layers"]
        .as_array()
        .and_then(|layers| layers.iter().map(Value::as_str).collect())
        .ok_or_else(|| Error::invalid("manifest.json lists no layer file names"))?;
    let diff_ids: Vec<&str> = config["rootfs"]["diff_ids"]
        .as_array()
        .and_then(|ids| ids.iter().map(Value::as_str).collect())
        .unwrap_or_default();
    if diff_ids.len() != names.len() {
        return Err(Error::invalid(format!(
            "{config_name} has {} layer digests for {} layers",
            diff_ids.len(),
            names.len()
        )));
    }
    let mut layers = Vec::new();
    for (name, diff_id) in names.into_iter().zip(diff_ids) {
        let stored = get(name)?;
        // An OCI layout keeps the layers as they were compressed, and the configuration's digest
        // is of the tar inside. The registry gets the compressed bytes as they are.
        let (tar, compressed) = if stored.starts_with(&[0x1f, 0x8b]) {
            let mut tar = Vec::new();
            GzDecoder::new(stored.as_slice())
                .take(LIMIT)
                .read_to_end(&mut tar)
                .map_err(|error| Error::invalid(format!("the layer {name} is damaged: {error}")))?;
            (tar, Some(stored.clone()))
        } else if stored.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            return Err(Error::invalid(format!(
                "the layer {name} is compressed with zstd, which isn't supported"
            )));
        } else {
            (stored.clone(), None)
        };
        if digest(&tar) != diff_id {
            return Err(Error::invalid(format!(
                "the layer {name} has another digest than the configuration lists"
            )));
        }
        layers.push(Blob::new(
            LAYER_TYPE,
            match compressed {
                Some(bytes) => bytes,
                None => compress(&tar)?,
            },
        ));
    }
    Ok(Image {
        config: Blob::new(CONFIG_TYPE, config_bytes.clone()),
        layers,
        os,
        architecture,
        variant: field("variant"),
    })
}

fn compress(tar: &[u8]) -> Result<Vec<u8>> {
    let mut gzip = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::default());
    gzip.write_all(tar)?;
    Ok(gzip.finish()?)
}

/// Every regular file of the archive by path.
fn entries(file: &[u8], limit: u64) -> Result<BTreeMap<String, Vec<u8>>> {
    let reader: Box<dyn Read + '_> = if file.starts_with(&[0x1f, 0x8b]) {
        Box::new(GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut remaining = limit;
    let mut archive = tar::Archive::new(reader);
    let mut files = BTreeMap::new();
    for entry in archive
        .entries()
        .map_err(|error| Error::invalid(format!("the image file is not a tar archive: {error}")))?
    {
        let mut entry =
            entry.map_err(|error| Error::invalid(format!("the image file is damaged: {error}")))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|error| Error::invalid(format!("the image file has a bad path: {error}")))?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_owned();
        // The header gives the size before any byte is read, so a file that would pass the limit
        // is refused without holding it.
        if entry.size() > remaining {
            return Err(Error::invalid(format!(
                "the image file holds more than {limit} bytes"
            )));
        }
        remaining -= entry.size();
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|error| Error::invalid(format!("the image file is damaged: {error}")))?;
        if files.insert(path.clone(), bytes).is_some() {
            return Err(Error::invalid(format!("the image file holds {path} twice")));
        }
    }
    Ok(files)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A docker-archive of one image with `layers`, as `podman save --format docker-archive`
    /// writes it, optionally gzip-compressed.
    pub(crate) fn archive(architecture: &str, layers: &[&[u8]], gzip: bool) -> Vec<u8> {
        let diff_ids: Vec<String> = layers.iter().map(|layer| digest(layer)).collect();
        let config = serde_json::to_vec(&json!({
            "architecture": architecture,
            "os": "linux",
            "rootfs": {"type": "layers", "diff_ids": diff_ids},
        }))
        .expect("the configuration serializes");
        let config_name = format!("{}.json", &digest(&config)["sha256:".len()..]);
        let layer_names: Vec<String> = diff_ids
            .iter()
            .map(|id| format!("{}.tar", &id["sha256:".len()..]))
            .collect();
        let manifest = serde_json::to_vec(&json!([{
            "Config": config_name,
            "RepoTags": ["localhost/example:1.0.0"],
            "Layers": layer_names,
        }]))
        .expect("the manifest serializes");
        let mut builder = tar::Builder::new(Vec::new());
        let mut add = |name: &str, bytes: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, bytes)
                .expect("the entry is added");
        };
        add("manifest.json", &manifest);
        add(&config_name, &config);
        for (name, layer) in layer_names.iter().zip(layers) {
            add(name, layer);
        }
        let tar = builder.into_inner().expect("the archive is finished");
        if gzip {
            compress(&tar).expect("the archive compresses")
        } else {
            tar
        }
    }

    #[test]
    fn a_plain_and_a_compressed_archive_give_the_same_image() {
        let plain = read(&archive("amd64", &[b"layer one", b"layer two"], false)).expect("reads");
        let packed = read(&archive("amd64", &[b"layer one", b"layer two"], true)).expect("reads");
        assert_eq!(
            plain.manifest().expect("manifest"),
            packed.manifest().expect("manifest")
        );
        assert_eq!(
            (plain.os.as_str(), plain.architecture.as_str()),
            ("linux", "amd64")
        );
        assert_eq!(plain.layers.len(), 2);
        assert_eq!(plain.blobs().count(), 3);
    }

    #[test]
    fn layers_are_gzip_with_the_digest_of_what_the_registry_gets() {
        let image = read(&archive("amd64", &[b"layer one"], false)).expect("reads");
        let layer = &image.layers[0];
        assert_eq!(layer.digest, digest(&layer.bytes));
        let mut tar = Vec::new();
        GzDecoder::new(layer.bytes.as_slice())
            .read_to_end(&mut tar)
            .expect("the layer is gzip");
        assert_eq!(tar, b"layer one");
        let manifest: Value =
            serde_json::from_slice(&image.manifest().expect("manifest").bytes).expect("json");
        assert_eq!(manifest["layers"][0]["digest"], json!(layer.digest));
        assert_eq!(manifest["layers"][0]["size"], json!(layer.bytes.len()));
        assert_eq!(manifest["config"]["digest"], json!(image.config.digest));
    }

    #[test]
    fn the_index_lists_each_platform_once_in_a_fixed_order() {
        let arm = read(&archive("arm64", &[b"a"], false)).expect("reads");
        let amd = read(&archive("amd64", &[b"b"], false)).expect("reads");
        let one = index(&[arm.clone(), amd.clone()]).expect("index");
        let other = index(&[amd.clone(), arm.clone()]).expect("index");
        assert_eq!(one, other);
        let value: Value = serde_json::from_slice(&one.bytes).expect("json");
        let platforms: Vec<&str> = value["manifests"]
            .as_array()
            .expect("manifests")
            .iter()
            .filter_map(|entry| entry["platform"]["architecture"].as_str())
            .collect();
        assert_eq!(platforms, ["amd64", "arm64"]);
        let error = index(&[amd.clone(), amd]).expect_err("a platform twice");
        assert!(
            error.to_string().contains("two container images"),
            "{error}"
        );
    }

    /// `verify` computes the digest of a published image again, so other bytes for the same files would refuse the
    /// images of older releases. rcr compresses a plain layer itself, so an update of `flate2` can change them too.
    #[test]
    fn an_index_keeps_the_digest_it_was_published_with() {
        let layer = b"layer one ".repeat(1000);
        let image = read(&archive("amd64", &[&layer], false)).expect("reads");
        let index = index(&[image]).expect("index");
        assert_eq!(
            String::from_utf8_lossy(&index.bytes),
            concat!(
                r#"{"manifests":[{"digest":"sha256:081d7fd068e187b4e33af1d9015bf5d02ab89f7ad70b7bc7955c3d35776d599f","#,
                r#""mediaType":"application/vnd.oci.image.manifest.v1+json","#,
                r#""platform":{"architecture":"amd64","os":"linux"},"size":400}],"#,
                r#""mediaType":"application/vnd.oci.image.index.v1+json","schemaVersion":2}"#,
            )
        );
    }

    #[test]
    fn a_layer_that_isnt_the_one_the_configuration_lists_is_refused() {
        let good = archive("amd64", &[b"layer one"], false);
        let tampered = {
            let mut entries = entries(&good, LIMIT).expect("entries");
            let name = entries
                .keys()
                .find(|name| name.ends_with(".tar"))
                .expect("a layer")
                .clone();
            entries.insert(name, b"changed".to_vec());
            let mut builder = tar::Builder::new(Vec::new());
            for (name, bytes) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, &name, bytes.as_slice())
                    .expect("added");
            }
            builder.into_inner().expect("finished")
        };
        let error = read(&tampered).expect_err("a changed layer");
        assert!(error.to_string().contains("another digest"), "{error}");
    }

    #[test]
    fn files_that_arent_one_image_are_refused() {
        assert!(read(b"not an archive").is_err());
        let empty = tar::Builder::new(Vec::new())
            .into_inner()
            .expect("finished");
        let error = read(&empty).expect_err("no manifest");
        assert!(
            error.to_string().contains("holds no manifest.json"),
            "{error}"
        );
    }

    fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, *bytes)
                .expect("added");
        }
        builder.into_inner().expect("finished")
    }

    /// An image in the layout of Docker 25 and newer: names under `blobs/sha256`, and layers
    /// kept compressed.
    fn oci_layout(layer: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let compressed = compress(layer).expect("compresses");
        let config = serde_json::to_vec(&json!({
            "architecture": "arm64", "os": "linux",
            "rootfs": {"type": "layers", "diff_ids": [digest(layer)]},
        }))
        .expect("config");
        let config_name = format!("blobs/sha256/{}", &digest(&config)[7..]);
        let layer_name = format!("blobs/sha256/{}", &digest(&compressed)[7..]);
        let manifest = serde_json::to_vec(&json!([{
            "Config": config_name, "RepoTags": ["x:1"], "Layers": [layer_name],
        }]))
        .expect("manifest");
        let file = tar_of(&[
            ("manifest.json", &manifest),
            (&config_name, &config),
            (&layer_name, &compressed),
        ]);
        (file, compressed)
    }

    #[test]
    fn a_layer_that_is_already_compressed_goes_to_the_registry_as_it_is() {
        let (file, compressed) = oci_layout(b"the layer");
        let image = read(&file).expect("reads an OCI layout");
        assert_eq!(image.layers[0].bytes, compressed);
        assert_eq!(image.layers[0].digest, digest(&compressed));
        assert_eq!(image.architecture, "arm64");
    }

    #[test]
    fn a_configuration_whose_name_holds_another_digest_is_refused() {
        let (_, _) = oci_layout(b"the layer");
        for (name, config) in [("blobs/sha256/", "{\"architecture\":\"x\"}"), ("", "{}")] {
            let digest_of_other = "0".repeat(64);
            let config_name = if name.is_empty() {
                format!("{digest_of_other}.json")
            } else {
                format!("{name}{digest_of_other}")
            };
            let manifest =
                serde_json::to_vec(&json!([{"Config": config_name, "Layers": []}])).expect("json");
            let file = tar_of(&[
                ("manifest.json", &manifest),
                (&config_name, config.as_bytes()),
            ]);
            let error = read(&file).expect_err("a wrong name");
            assert!(
                error.to_string().contains("another digest than its name"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_zstd_layer_is_refused_by_name() {
        let layer = [0x28, 0xb5, 0x2f, 0xfd, 1, 2, 3];
        let config = serde_json::to_vec(&json!({
            "architecture": "amd64", "os": "linux", "rootfs": {"diff_ids": [digest(&layer)]},
        }))
        .expect("config");
        let manifest =
            serde_json::to_vec(&json!([{"Config": "c.json", "Layers": ["l"]}])).expect("json");
        let file = tar_of(&[
            ("manifest.json", &manifest),
            ("c.json", &config),
            ("l", &layer),
        ]);
        let error = read(&file).expect_err("zstd");
        assert!(error.to_string().contains("zstd"), "{error}");
    }

    #[test]
    fn a_path_twice_and_an_oversized_file_are_refused() {
        let twice = tar_of(&[("a", b"1"), ("a", b"2")]);
        let error = entries(&twice, LIMIT).expect_err("a path twice");
        assert!(error.to_string().contains("holds a twice"), "{error}");
        let big = tar_of(&[("a", &[0_u8; 4096])]);
        let error = entries(&big, 1024).expect_err("too large");
        assert!(
            error.to_string().contains("more than 1024 bytes"),
            "{error}"
        );
        assert!(entries(&big, LIMIT).is_ok());
    }
}
