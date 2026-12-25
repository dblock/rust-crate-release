use super::*;
use crate::container::archive::{read, tests::archive};

const ALPINE: &str = "NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.25.1\n";
const DEBIAN: &str = "ID=debian\nVERSION_ID=\"13\"\n";
const MUSL: &str =
    "C:Q1abc=\nP:musl\nV:1.2.6-r2\nA:x86_64\nL:MIT\no:musl\nF:lib\nR:ld-musl-x86_64.so.1\n\n";
const SSL: &str = "P:libssl3\nV:3.5.4-r0\nA:x86_64\nL:Apache-2.0\no:openssl\n\n";

enum Entry<'a> {
    File(&'a str, &'a str),
    Link(&'a str, &'a str),
    Directory(&'a str),
}
use Entry::{Directory, File, Link};

fn layer(entries: &[Entry]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(0);
        match entry {
            File(path, contents) => {
                header.set_size(contents.len() as u64);
                builder.append_data(&mut header, path, contents.as_bytes())
            }
            Link(path, target) => {
                header.set_entry_type(tar::EntryType::Symlink);
                builder.append_link(&mut header, path, target)
            }
            Directory(path) => {
                header.set_entry_type(tar::EntryType::Directory);
                builder.append_data(&mut header, path, std::io::empty())
            }
        }
        .unwrap();
    }
    builder.into_inner().unwrap()
}

fn system_of(layers: &[&[Entry]]) -> Result<Option<System>> {
    let layers: Vec<_> = layers.iter().map(|entries| layer(entries)).collect();
    let layers: Vec<_> = layers.iter().map(Vec::as_slice).collect();
    system(&read(&archive("amd64", &layers, false))?)
}

fn names(system: &System) -> Vec<&str> {
    system
        .packages
        .iter()
        .map(|package| package.name.as_str())
        .collect()
}

fn refused(layers: &[&[Entry]], reason: &str) {
    let error = system_of(layers).unwrap_err().to_string();
    assert!(error.contains(reason), "{error}");
}

#[test]
fn an_image_from_scratch_has_no_operating_system() -> Result {
    assert_eq!(system_of(&[&[File("widget", "program")]])?, None);
    Ok(())
}

#[test]
fn alpine_packages_have_their_source_and_license() -> Result {
    let system = system_of(&[&[
        Link("etc/os-release", "../usr/lib/os-release"),
        File("usr/lib/os-release", ALPINE),
        File("lib/apk/db/installed", &format!("{MUSL}{SSL}")),
    ]])?
    .unwrap();
    let package = |name: &str, version: &str, source: Option<&str>, license: &str| Package {
        kind: "apk",
        name: name.into(),
        version: version.into(),
        architecture: "x86_64".into(),
        source: source.map(Into::into),
        license: Some(license.into()),
    };
    assert_eq!(
        system,
        System {
            id: "alpine".into(),
            version: Some("3.25.1".into()),
            packages: vec![
                package("musl", "1.2.6-r2", None, "MIT"),
                package("libssl3", "3.5.4-r0", Some("openssl"), "Apache-2.0"),
            ],
        }
    );
    Ok(())
}

#[test]
fn wolfi_has_its_database_below_usr_and_no_version() -> Result {
    let system = system_of(&[&[
        File("etc/os-release", "ID=wolfi\n"),
        Link("lib", "usr/lib"),
        File("./usr/lib/apk/db/installed", MUSL),
    ]])?
    .unwrap();
    assert_eq!((system.id.as_str(), &system.version), ("wolfi", &None));
    assert_eq!(names(&system), ["musl"]);
    Ok(())
}

#[test]
fn the_os_release_file_in_etc_comes_first() -> Result {
    let system = system_of(&[
        &[
            File("usr/lib/os-release", ALPINE),
            Link("etc/os-release", "../usr/lib/os-release"),
            File("lib/apk/db/installed", MUSL),
        ],
        &[File("etc/os-release", "ID=derived\nVERSION_ID=\"\"\n")],
    ])?
    .unwrap();
    assert_eq!((system.id.as_str(), system.version), ("derived", None));
    Ok(())
}

#[test]
fn debian_leaves_out_removed_packages() -> Result {
    let status = "Package: libc6\nStatus: install ok installed\nArchitecture: amd64\nSource: glibc (2.41-12)\nVersion: 2.41-12+deb13u1\nDescription: GNU C Library\n Version: not a field\n\n\
        Package: gone\nStatus: deinstall ok config-files\nArchitecture: amd64\nVersion: 1\n\n\
        Package: held\nStatus: hold ok installed\nArchitecture: all\nSource: other\nVersion: 1:2.0\n";
    let system = system_of(&[&[
        File("usr/lib/os-release", DEBIAN),
        File("var/lib/dpkg/status", status),
    ]])?
    .unwrap();
    assert_eq!(system.version.as_deref(), Some("13"));
    let packages: Vec<_> = system
        .packages
        .iter()
        .map(|package| {
            (
                package.name.as_str(),
                package.version.as_str(),
                package.source.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        packages,
        [
            ("libc6", "2.41-12+deb13u1", Some("glibc@2.41-12")),
            ("held", "1:2.0", Some("other")),
        ]
    );
    Ok(())
}

#[test]
fn distroless_has_a_file_for_each_package() -> Result {
    let system = system_of(&[
        &[
            File("usr/lib/os-release", DEBIAN),
            File(
                "var/lib/dpkg/status.d/base-files",
                "Package: base-files\nVersion: 13\nArchitecture: amd64\n",
            ),
            File(
                "var/lib/dpkg/status.d/base-files.md5sums",
                "0  etc/passwd\n",
            ),
        ],
        &[File(
            "var/lib/dpkg/status.d/tzdata",
            "Package: tzdata\nVersion: 2026c-0\nArchitecture: all\n",
        )],
    ])?
    .unwrap();
    assert_eq!(names(&system), ["base-files", "tzdata"]);
    Ok(())
}

#[test]
fn later_layers_replace_and_remove_files() -> Result {
    let base: &[Entry] = &[
        File("usr/lib/os-release", ALPINE),
        File("lib/apk/db/installed", MUSL),
    ];
    let both = format!("{MUSL}{SSL}");
    let added: &[Entry] = &[Directory("lib/apk/db"), File("lib/apk/db/installed", &both)];
    assert_eq!(
        names(&system_of(&[base, added])?.unwrap()),
        ["musl", "libssl3"]
    );
    // An opaque directory hides earlier layers, and keeps the files of its own layer before and after it.
    let opaque: &[Entry] = &[
        File("lib/apk/db/installed", SSL),
        File("lib/apk/.wh..wh..opq", ""),
    ];
    assert_eq!(names(&system_of(&[base, opaque])?.unwrap()), ["libssl3"]);
    // A link that replaces a directory hides the files in it.
    let linked: &[Entry] = &[
        Link("lib", "usr/lib"),
        File("usr/lib/apk/db/installed", SSL),
    ];
    assert_eq!(names(&system_of(&[base, linked])?.unwrap()), ["libssl3"]);
    for removed in [
        File("lib/apk/db/.wh.installed", ""),
        File(".wh.lib", ""),
        File("lib/.wh..wh..opq", ""),
    ] {
        refused(
            &[base, &[removed]],
            "based on alpine and has no apk or dpkg",
        );
    }
    // Everything of the base can go.
    assert_eq!(system_of(&[base, &[File(".wh..wh..opq", "")]])?, None);
    Ok(())
}

#[test]
fn systems_that_cannot_be_read_are_refused() -> Result {
    let release = || File("usr/lib/os-release", ALPINE);
    refused(
        &[&[File("etc/os-release", "ID=\"fedora\"\n")]],
        "based on fedora and has no apk or dpkg packages; set sbom to the path",
    );
    for database in [
        "var/lib/rpm/Packages",
        "usr/lib/sysimage/rpm/rpmdb.sqlite",
        "var/lib/pacman/local/zlib-1.3-1/desc",
    ] {
        let reason = format!("cannot read {database}");
        // CentOS 6 has no os-release file.
        refused(&[&[File(database, "packages")]], &reason);
        let mixed = [
            release(),
            File("lib/apk/db/installed", MUSL),
            File(database, "packages"),
        ];
        refused(&[&mixed], &reason);
        refused(&[&[Link(database, "/data/packages")]], &reason);
        assert_eq!(system_of(&[&[File(database, "")]])?, None);
        // A later layer can remove or empty it.
        let (directory, name) = database.rsplit_once('/').unwrap();
        for later in [format!("{directory}/.wh.{name}"), database.to_owned()] {
            let system = system_of(&[&mixed, &[File(&later, "")]])?.unwrap();
            assert_eq!(names(&system), ["musl"]);
        }
    }
    refused(
        &[&[File("lib/apk/db/installed", MUSL)]],
        "no readable os-release",
    );
    refused(
        &[&[Link("etc/os-release", "/opt/os-release")]],
        "no readable os-release",
    );
    refused(&[&[File("etc/os-release", "NAME=x\n")]], "has no ID");
    refused(
        &[&[release(), Link("lib/apk/db/installed", "/data/installed")]],
        "lib/apk/db/installed is a link",
    );
    refused(
        &[&[
            release(),
            File("lib/apk/db/installed", "P:musl\nA:x86_64\n"),
        ]],
        "an installed package has no V field",
    );
    let error = system(&read(&archive("amd64", &[b"not a tar"], false))?).unwrap_err();
    assert!(error.to_string().contains("layer is damaged"), "{error}");
    let mut windows = read(&archive("amd64", &[], false))?;
    windows.os = "windows".into();
    let error = system(&windows).unwrap_err();
    assert!(error.to_string().contains("windows image"), "{error}");
    Ok(())
}
