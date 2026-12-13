// Punto de entrada de escritorio (para probar la interfaz en Linux); en Android entra por lib.rs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    pandacolmena_movil_lib::run()
}
