//! La mascota (el Pokémon de la barra de Claude Code) dibujada por la app: la terminal VTE no
//! tiene el protocolo gráfico de kitty, así que el GIF animado va encima de la terminal, en la
//! esquina de arriba a la derecha. El GIF lo baja y lo guarda en caché el programa `mascota`.

use gtk::gdk_pixbuf::{InterpType, PixbufAnimation, PixbufAnimationIter};
use gtk::prelude::*;
use gtk::{gdk, glib};
use adw::prelude::*;
use pandacolmena_proto::Cliente;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

/// Alto del sprite en pantalla: los legendarios y singulares, un poco más grandes.
const ALTO: i32 = 95;
const ALTO_LEGENDARIO: i32 = 140;

/// Legendarios y singulares de las generaciones 1 a 5 (la mascota usa del #1 al #649).
const LEGENDARIOS: &[u32] = &[
    144, 145, 146, 150, 151, // Articuno, Zapdos, Moltres, Mewtwo, Mew
    243, 244, 245, 249, 250, 251, // Raikou, Entei, Suicune, Lugia, Ho-Oh, Celebi
    377, 378, 379, 380, 381, 382, 383, 384, 385, 386, // Regis, Latias, Latios, Kyogre, Groudon, Rayquaza, Jirachi, Deoxys
    480, 481, 482, 483, 484, 485, 486, 487, 488, 489, 490, 491, 492, 493, // Sinnoh, de Uxie a Arceus
    494, 638, 639, 640, 641, 642, 643, 644, 645, 646, 647, 648, 649, // Teselia, de Victini a Genesect
];

pub struct Mascota {
    pub imagen: gtk::Picture,
    actual: RefCell<Option<(u32, bool)>>,
    /// Sube cada vez que cambia el Pokémon: la animación anterior se detiene sola.
    generacion: Cell<u64>,
    alto: Cell<i32>,
}

impl Mascota {
    pub fn nueva() -> Rc<Self> {
        let imagen = gtk::Picture::builder()
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_end(18)
            .margin_top(8)
            .can_target(false)
            .can_shrink(false)
            .visible(false)
            .build();
        Rc::new(Mascota { imagen, actual: RefCell::new(None), generacion: Cell::new(0), alto: Cell::new(ALTO) })
    }

    /// Muestra el Pokémon (número, shiny) o lo esconde con None.
    pub fn mostrar(self: &Rc<Self>, pokemon: Option<(u32, bool)>) {
        let Some(p) = pokemon else {
            self.imagen.set_visible(false);
            return;
        };
        if *self.actual.borrow() == Some(p) {
            self.imagen.set_visible(self.imagen.paintable().is_some());
            return;
        }
        *self.actual.borrow_mut() = Some(p);
        self.alto.set(if LEGENDARIOS.contains(&p.0) { ALTO_LEGENDARIO } else { ALTO });
        let turno = self.generacion.get() + 1;
        self.generacion.set(turno);
        self.imagen.set_visible(false);
        self.imagen.set_paintable(None::<&gdk::Paintable>);
        let yo = self.clone();
        glib::spawn_future_local(async move {
            let ruta = gtk::gio::spawn_blocking(move || ruta_gif(p.0, p.1)).await.ok().flatten();
            if yo.generacion.get() != turno {
                return;
            }
            let Some(anim) = ruta.and_then(|r| PixbufAnimation::from_file(r).ok()) else { return };
            let iter = anim.iter(Some(SystemTime::now()));
            yo.imagen.set_visible(true);
            yo.cuadro(iter, turno);
        });
    }

    fn cuadro(self: &Rc<Self>, iter: PixbufAnimationIter, turno: u64) {
        if self.generacion.get() != turno {
            return;
        }
        let pix = iter.pixbuf();
        // Al tamaño exacto sin perder el pixel art: se agranda por el entero de arriba sin suavizar
        // y después se achica suave hasta el alto pedido.
        let (w, h) = (pix.width(), pix.height().max(1));
        let f = self.alto.get() as f64 / h as f64;
        let k = (f.ceil() as i32).max(1);
        let final_ = pix
            .scale_simple(w * k, h * k, InterpType::Nearest)
            .and_then(|g| g.scale_simple((w as f64 * f).round() as i32, (h as f64 * f).round() as i32, InterpType::Bilinear));
        if let Some(final_) = final_ {
            #[allow(deprecated)]
            self.imagen.set_paintable(Some(&gdk::Texture::for_pixbuf(&final_)));
        }
        let Some(espera) = iter.delay_time() else { return };
        let espera = espera.max(Duration::from_millis(20));
        let yo = self.clone();
        glib::timeout_add_local_once(espera, move || {
            iter.advance(SystemTime::now());
            yo.cuadro(iter, turno);
        });
    }
}

/// Ruta del GIF en la caché de `mascota`; si no está, se lo pide a `mascota gif` (lo baja).
fn ruta_gif(num: u32, shiny: bool) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let ruta = format!("{home}/.cache/mascota/sprites/{num}{}.gif", if shiny { "-shiny" } else { "" });
    if std::path::Path::new(&ruta).exists() {
        return Some(ruta);
    }
    let mut c = std::process::Command::new(format!("{home}/.local/bin/mascota"));
    c.args(["gif", &num.to_string()]);
    if shiny {
        c.arg("shiny");
    }
    let salida = c.output().ok()?;
    let r = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    (salida.status.success() && !r.is_empty()).then_some(r)
}

/// Menú del botón de la mascota (cabecera de la barra lateral). Las órdenes van a todos los equipos.
pub fn menu(estado: &crate::Rc_, boton: &gtk::MenuButton) {
    let enviar = {
        let e = estado.clone();
        move |orden: &str| {
            for enl in &e.borrow().enlaces {
                enl.enviar(&Cliente::Mascota { orden: orden.to_string() });
            }
        }
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let visible = !std::path::Path::new(&format!("{home}/.config/mascota/barra-oculta")).exists();

    let mostrar = adw::SwitchRow::builder().title("Mostrar la mascota").active(visible).build();
    let otro = adw::ButtonRow::builder().title("Otro Pokémon").start_icon_name("view-refresh-symbolic").build();
    let azar = adw::ButtonRow::builder().title("Uno al azar por sesión").start_icon_name("media-playlist-shuffle-symbolic").build();
    let nombre = adw::EntryRow::builder().title("Elegir por nombre (en inglés: pikachu, eevee…)").show_apply_button(true).build();
    let lista = gtk::ListBox::new();
    lista.set_selection_mode(gtk::SelectionMode::None);
    lista.add_css_class("boxed-list");
    for w in [mostrar.upcast_ref::<gtk::Widget>(), otro.upcast_ref(), azar.upcast_ref(), nombre.upcast_ref()] {
        lista.append(w);
    }
    lista.set_width_request(340);
    let pop = gtk::Popover::builder().child(&lista).build();
    boton.set_popover(Some(&pop));

    let en = enviar.clone();
    mostrar.connect_active_notify(move |s| en(if s.is_active() { "mostrar" } else { "ocultar" }));
    let (en, m) = (enviar.clone(), mostrar.clone());
    otro.connect_activated(move |_| {
        m.set_active(true);
        en("otro");
    });
    let (en, m) = (enviar.clone(), mostrar.clone());
    azar.connect_activated(move |_| {
        m.set_active(true);
        en("aleatorio");
    });
    let (en, m) = (enviar, mostrar);
    nombre.connect_apply(move |r| {
        let n = r.text().trim().to_lowercase().replace(' ', "-");
        if !n.is_empty() {
            m.set_active(true);
            en(&n);
            r.set_text("");
        }
    });
}
