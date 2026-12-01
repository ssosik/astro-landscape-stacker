//! Print what rawler decodes from a file: dimensions, levels, WB, matrices, orientation.

fn main() {
    for path in std::env::args().skip(1) {
        let t = std::time::Instant::now();
        let img = rawler::decode_file(&path).expect("decode");
        println!("== {path} ({:.2}s)", t.elapsed().as_secs_f32());
        println!(
            "make/model {} {}  {}x{} cpp={} bps={}",
            img.make, img.model, img.width, img.height, img.cpp, img.bps
        );
        println!("photometric {:?}", img.photometric);
        println!("wb {:?}  white {:?}  black {:?}", img.wb_coeffs, img.whitelevel, img.blacklevel.as_vec());
        println!("active {:?} crop {:?} orient {:?}", img.active_area, img.crop_area, img.orientation);
        println!("color_matrix {:?}", img.color_matrix);
        println!("xyz_to_cam {:?}", img.xyz_to_cam);
        let px = img.data.as_f32();
        let (mn, mx) = px.iter().fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
        println!(
            "data {} values, min {mn} max {mx}, float={}",
            px.len(),
            matches!(img.data, rawler::RawImageData::Float(_))
        );
        let mut keys: Vec<_> = img.dng_tags.keys().collect();
        keys.sort();
        println!("dng tags {keys:?}");
    }
}
