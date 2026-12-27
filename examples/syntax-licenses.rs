//! Prints the licenses of the syntaxes and color themes that two-face builds in.

fn main() {
    println!("{}", two_face::acknowledgement::listing().to_md());
}
