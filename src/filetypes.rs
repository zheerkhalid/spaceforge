//! File-type categories: which extension belongs where, and the colour each
//! category gets in the treemap and the charts.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Category {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Code,
    Program,
    System,
    Data,
    DiskImage,
    Font,
    Other,
}

impl Category {
    pub const ALL: [Category; 12] = [
        Category::Video,
        Category::Audio,
        Category::Image,
        Category::Document,
        Category::Archive,
        Category::Code,
        Category::Program,
        Category::System,
        Category::Data,
        Category::DiskImage,
        Category::Font,
        Category::Other,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Video => "Video",
            Category::Audio => "Audio",
            Category::Image => "Images",
            Category::Document => "Documents",
            Category::Archive => "Archives",
            Category::Code => "Code",
            Category::Program => "Programs",
            Category::System => "System",
            Category::Data => "Data",
            Category::DiskImage => "Disk images",
            Category::Font => "Fonts",
            Category::Other => "Other",
        }
    }

    /// Base colour (RGB). Chosen to stay apart from each other on both the
    /// dark and the light background.
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Category::Video => [0x7c, 0x6c, 0xf6],
            Category::Audio => [0xe8, 0x5d, 0xa8],
            Category::Image => [0x2f, 0xb8, 0x8a],
            Category::Document => [0x3d, 0x9b, 0xf0],
            Category::Archive => [0xe9, 0xa2, 0x3b],
            Category::Code => [0x35, 0xc4, 0xd6],
            Category::Program => [0xf0, 0x6a, 0x4f],
            Category::System => [0x8a, 0x97, 0xa8],
            Category::Data => [0xa9, 0xc9, 0x4a],
            Category::DiskImage => [0xb0, 0x7a, 0xe8],
            Category::Font => [0xd9, 0x8c, 0x6a],
            Category::Other => [0x5e, 0x6b, 0x7a],
        }
    }
}

/// Category of a lower-case extension without the dot.
pub fn category_of(ext: &str) -> Category {
    match ext {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg"
        | "m2ts" | "vob" | "3gp" | "ogv" | "mts" | "divx" | "rmvb" | "braw" | "mxf" => {
            Category::Video
        }
        "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "opus" | "wma" | "aiff" | "aif"
        | "mid" | "midi" | "ape" | "alac" | "amr" | "mka" | "dsf" => Category::Audio,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" | "heif"
        | "avif" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "psd"
        | "psb" | "ai" | "svg" | "ico" | "xcf" | "kra" | "eps" | "indd" | "tga" | "dds" | "exr"
        | "hdr" | "jxl" => Category::Image,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "rtf" | "txt" | "md" | "epub" | "mobi" | "azw3" | "djvu" | "csv" | "tsv" | "pages"
        | "numbers" | "key" | "one" | "pub" | "vsdx" | "xps" | "tex" | "msg" | "eml" | "chm" => {
            Category::Document
        }
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" | "cab" | "lz"
        | "lz4" | "lzma" | "arj" | "z" | "jar" | "war" | "apk" | "aab" | "ipa" | "appx"
        | "msix" | "nupkg" | "deb" | "rpm" | "pkg" | "whl" | "crate" => Category::Archive,
        "rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "java" | "kt" | "swift" | "go" | "py"
        | "js" | "mjs" | "ts" | "tsx" | "jsx" | "php" | "rb" | "pl" | "lua" | "sh" | "ps1"
        | "bat" | "cmd" | "html" | "htm" | "css" | "scss" | "less" | "json" | "xml" | "yaml"
        | "yml" | "toml" | "ini" | "cfg" | "conf" | "sql" | "vue" | "svelte" | "dart" | "r"
        | "m" | "asm" | "vb" | "fs" | "scala" | "gradle" | "cmake" | "proto" | "ipynb" | "map"
        | "lock" | "rlib" | "rmeta" | "o" | "obj" | "lib" | "a" | "pdb" | "ilk" | "class"
        | "pyc" | "d" | "wasm" => Category::Code,
        "exe" | "dll" | "msi" | "msp" | "msu" | "com" | "scr" | "ocx" | "cpl" | "appimage"
        | "so" | "dylib" | "node" | "pyd" | "xll" | "ax" | "mui" | "winmd" => Category::Program,
        "sys" | "drv" | "dat" | "log" | "tmp" | "temp" | "bak" | "old" | "etl" | "evtx" | "dmp"
        | "mdmp" | "hdmp" | "cat" | "inf" | "manifest" | "mum" | "reg" | "pf" | "lnk" | "url"
        | "db-wal" | "db-shm" | "cache" | "chk" | "blf" | "regtrans-ms" | "swp" | "part"
        | "crdownload" | "nls" | "pnf" | "sdb" | "bin" | "pma" => Category::System,
        "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "mdf" | "ldf" | "ndf" | "frm" | "ibd"
        | "myd" | "myi" | "dbf" | "parquet" | "avro" | "orc" | "feather" | "h5" | "hdf5"
        | "npy" | "npz" | "pkl" | "pt" | "pth" | "onnx" | "safetensors" | "gguf" | "ckpt"
        | "tflite" | "pb" | "pak" | "bundle" | "assets" | "unity3d" | "uasset" | "wad" | "vpk"
        | "pst" | "ost" | "edb" | "idx" | "pack" | "rdb" | "ldb" | "sst" | "bson" | "ndjson"
        | "jsonl" | "blend" | "fbx" | "glb" | "gltf" | "stl" | "dwg" | "dxf" => Category::Data,
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "wim" | "esd" | "dmg"
        | "nrg" | "cue" | "ova" | "ovf" | "vmem" | "vmsn" | "avhdx" | "swm" | "tib" | "gho"
        | "sparseimage" => Category::DiskImage,
        "ttf" | "otf" | "ttc" | "woff" | "woff2" | "fon" | "eot" | "pfb" | "pfm" => Category::Font,
        _ => Category::Other,
    }
}

/// Colour for one extension: the category colour, shifted a little per
/// extension so neighbouring types in the treemap can be told apart.
pub fn ext_rgb(ext: &str, category: Category) -> [u8; 3] {
    let base = category.rgb();
    if ext.is_empty() {
        return base;
    }
    let h = ext.bytes().fold(0x811c_9dc5u32, |a, b| {
        (a ^ b as u32).wrapping_mul(0x0100_0193)
    });
    // -14 % .. +14 % brightness.
    let k = 0.86 + (h % 29) as f32 / 100.0;
    let f = |c: u8| ((c as f32 * k).round()).clamp(0.0, 255.0) as u8;
    [f(base[0]), f(base[1]), f(base[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_extensions_are_classified() {
        assert_eq!(category_of("mkv"), Category::Video);
        assert_eq!(category_of("flac"), Category::Audio);
        assert_eq!(category_of("jpg"), Category::Image);
        assert_eq!(category_of("docx"), Category::Document);
        assert_eq!(category_of("7z"), Category::Archive);
        assert_eq!(category_of("rs"), Category::Code);
        assert_eq!(category_of("dll"), Category::Program);
        assert_eq!(category_of("sys"), Category::System);
        assert_eq!(category_of("sqlite"), Category::Data);
        assert_eq!(category_of("vhdx"), Category::DiskImage);
        assert_eq!(category_of("ttf"), Category::Font);
        assert_eq!(category_of("qqq"), Category::Other);
        assert_eq!(category_of(""), Category::Other);
    }

    #[test]
    fn categories_are_indexed_in_order_and_distinct() {
        for (i, c) in Category::ALL.iter().enumerate() {
            assert_eq!(c.index(), i);
            assert!(!c.label().is_empty());
        }
        let mut colours: Vec<[u8; 3]> = Category::ALL.iter().map(|c| c.rgb()).collect();
        colours.sort();
        colours.dedup();
        assert_eq!(colours.len(), Category::ALL.len());
    }

    #[test]
    fn extension_colours_stay_near_their_category() {
        let base = Category::Video.rgb();
        let c = ext_rgb("mkv", Category::Video);
        for i in 0..3 {
            assert!((c[i] as i32 - base[i] as i32).abs() <= 40);
        }
        assert_eq!(ext_rgb("", Category::Other), Category::Other.rgb());
        assert_eq!(ext_rgb("mkv", Category::Video), c);
    }
}
