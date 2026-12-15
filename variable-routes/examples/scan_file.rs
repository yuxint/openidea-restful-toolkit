fn main() {
    for path in std::env::args().skip(1) {
        let text = std::fs::read_to_string(&path).expect("read");
        println!("== {path}");
        for route in openidea_plugin_variable_routes::scan::scan_java(&text) {
            println!("{:?} {} (line {})", route.methods, route.path, route.line + 1);
        }
    }
}
