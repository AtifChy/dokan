use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
};
// Rebuild inert format fixtures from the explicitly downloaded compiler and authored inputs.
fn main() {
    let mode = std::env::args().nth(1).unwrap();
    if mode == "compiler" {
        let file = fs::File::open("work/inno-fixture/compiler-setup.exe").unwrap();
        let mut archive = inno::Inno::new(file).unwrap();
        let mut files = archive.streaming_files(|entry| {
            entry.file().r#type() == inno::entry::file::FileType::UserFile
        });
        while let Some(entry) = files.next() {
            let (entry, mut reader) = entry.unwrap();
            let destination = entry.file().destination().unwrap();
            let normalized_destination = destination.to_relative_path(inno::path::ByName).unwrap();
            let relative = normalized_destination.as_path();
            assert!(
                relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
            );
            let path = Path::new("work/inno-fixture/compiler").join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut output = fs::File::create(path).unwrap();
            std::io::copy(&mut reader, &mut output).unwrap();
        }
    } else {
        let bytes = fs::read(format!("work/inno-fixture/output/{mode}.exe")).unwrap();
        let mut original = Cursor::new(&bytes);
        let archive = inno::Inno::new(&mut original).unwrap();
        let loader = archive.setup_loader();
        let header = loader.header_offset() as usize;
        let data = loader.data_offset() as usize;
        let base = header.min(data);
        drop(archive);
        let end = original.position() as usize;
        println!("header ends at {end}, total={}", bytes.len());
        println!(
            "original header={header} data={data} {:?}",
            &bytes[data..data + 4]
        );
        // Retain only the format data, with an inert legacy locator instead of executable PE code.
        let mut fixture = vec![0; 128];
        fixture[48..52].copy_from_slice(b"Inno");
        fixture[52..56].copy_from_slice(&64u32.to_le_bytes());
        fixture[56..60].copy_from_slice(&(!64u32).to_le_bytes());
        let mut table = b"rDlPtS\xcd\xe6\xd7{\x0b*".to_vec();
        table.extend_from_slice(&1u32.to_le_bytes());
        for value in [
            0,
            0,
            0,
            0,
            (128 + header - base) as u32,
            (128 + data - base) as u32,
        ] {
            table.extend_from_slice(&value.to_le_bytes());
        }
        table.extend_from_slice(&crc32fast::hash(&table).to_le_bytes());
        fixture[64..64 + table.len()].copy_from_slice(&table);
        fixture.extend_from_slice(&bytes[base..end]);
        let mut archive = inno::Inno::new(Cursor::new(&fixture)).unwrap();
        println!(
            "fixture header={} data={} {:?}",
            archive.setup_loader().header_offset(),
            archive.setup_loader().data_offset(),
            &fixture[128 + data - base..128 + data - base + 4]
        );
        for entry in archive.file_locations() {
            println!("location {:?}", entry);
        }
        let mut files = archive.streaming_files(|_| true);
        while let Some(result) = files.next() {
            let (entry, mut reader) = result.unwrap();
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).unwrap();
            println!(
                "{} {}",
                entry
                    .file()
                    .destination()
                    .map(|destination| destination.as_str())
                    .unwrap_or(""),
                bytes.len()
            );
        }
        fs::create_dir_all("crates/dokan-core/tests/fixtures/inno").unwrap();
        fs::write(
            format!("crates/dokan-core/tests/fixtures/inno/{mode}.hex"),
            hex::encode(fixture),
        )
        .unwrap();
    }
}
