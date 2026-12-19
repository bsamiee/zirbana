mod backend {
    include!("backend/mod.rs");
}

fn main() {
    println!("{} {}", geo::WORD, backend::PROOF);
}
