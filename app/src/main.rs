//! PandaColmena — organiza y controla los agentes de IA (Claude Code, OpenCode) de la laptop y la torre.
//!
//! Barra lateral con los agentes de cada equipo (y sus subagentes), su estado en vivo y los
//! pendientes de `mem`; al centro, la terminal del agente elegido; a la derecha, sus detalles
//! (uso, tareas, archivos, sesiones). Los agentes viven en `pandacolmenad` de cada equipo: cerrar
//! la app no los detiene. También muestra las sesiones de Claude Code abiertas fuera de la app.

mod conexion;
mod nuevo;
mod panel;
// El enrutador vive en el daemon (lo usa también la app del celular); aquí se comparte el archivo.
#[path = "../../daemon/src/enrutador.rs"]
#[allow(dead_code)]
mod enrutador;
mod mascota;
mod terminal;

use adw::prelude::*;
use conexion::{Enlace, Evento, Maquina};
use gtk::{gio, glib};
use pandacolmena_proto::{Agente, Cliente, Detalles, Estado, Pendiente, Servidor, Tipo};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use vte::prelude::*;

const APP_ID: &str = "io.pandacolmena.PandaColmena";
const MODELOS: [(&str, &str); 4] = [("Opus", "opus"), ("Sonnet", "sonnet"), ("Haiku", "haiku"), ("Fable", "fable")];
const ESFUERZOS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub struct Ui {
    pub app: adw::Application,
    pub ventana: adw::ApplicationWindow,
    lista: gtk::ListBox,
    pila: gtk::Stack,
    titulo: adw::WindowTitle,
    divisor: gtk::Paned,
    divisor_detalles: gtk::Paned,
    toasts: adw::ToastOverlay,
    permiso: gtk::Revealer,
    permiso_texto: gtk::Label,
    permiso_siempre: gtk::Button,
    cerrar: gtk::Button,
    renombrar: gtk::Button,
    mascota: Rc<mascota::Mascota>,
    btn_mascota: gtk::MenuButton,
    btn_locales: gtk::Button,
    pub detalles: gtk::Box,
    pub panel: gtk::ScrolledWindow,
    pub pendientes: gtk::Box,
    controles: gtk::Box,
    modelo: gtk::DropDown,
    esfuerzo: gtk::DropDown,
    externo: adw::StatusPage,
    externo_ir: gtk::Button,
}

pub struct App {
    pub maquinas: Vec<Maquina>,
    pub enlaces: Vec<Enlace>,
    estado_maquina: Vec<Result<String, String>>,
    agentes: Vec<Vec<Agente>>,
    /// Modelos de IA locales cargados en la gráfica de cada equipo (Ollama).
    locales: Vec<Vec<String>>,
    terminales: HashMap<(usize, u32), vte::Terminal>,
    /// Agente que estabas mirando cuando se cayó la conexión con su equipo.
    seleccion_pendiente: Option<(usize, u32)>,
    pub seleccion: Option<(usize, u32)>,
    reconstruyendo: Cell<bool>,
    actualizando: Cell<bool>,
    pub modelos_opencode: Rc<RefCell<Vec<String>>>,
    /// Quien espera una lista de carpetas (el diálogo de nuevo agente, mientras está abierto).
    pub carpetas: Option<Rc<dyn Fn(usize, String, Vec<String>)>>,
    pub detalles: HashMap<(usize, u32), Detalles>,
    pub pendientes: Vec<Pendiente>,
    /// Color por contexto: nombre y patrón (`~/.config/pandacolmena/proyectos.json`).
    proyectos: Vec<(String, regex::Regex)>,
    /// Índice de este equipo en `maquinas`.
    pub local: Option<usize>,
    pub ui: Ui,
}

impl App {
    /// Contexto del agente (nombre e índice de color) según su carpeta o el título de la sesión.
    pub fn contexto(&self, ag: &Agente) -> Option<(String, usize)> {
        let texto = format!("{} {}", ag.carpeta, ag.titulo.as_deref().unwrap_or(""));
        self.proyectos.iter().enumerate().find(|(_, (_, r))| r.is_match(&texto)).map(|(i, (n, _))| (n.clone(), i))
    }
}

pub type Rc_ = Rc<RefCell<App>>;

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(activar);
    app.run()
}

fn cargar_proyectos() -> Vec<(String, regex::Regex, String)> {
    let home = std::env::var("HOME").unwrap_or_default();
    let Ok(txt) = std::fs::read_to_string(format!("{home}/.config/pandacolmena/proyectos.json")) else {
        return Vec::new();
    };
    let v: serde_json::Value = serde_json::from_str(&txt).unwrap_or_default();
    v["proyectos"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|p| {
                    let r = regex::RegexBuilder::new(p["patron"].as_str()?).case_insensitive(true).build().ok()?;
                    Some((p["nombre"].as_str()?.to_string(), r, p["color"].as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn activar(app: &adw::Application) {
    if let Some(v) = app.active_window() {
        v.present();
        return;
    }
    let proyectos = cargar_proyectos();
    estilos(&proyectos);
    let ui = construir(app);
    let maquinas = conexion::maquinas();
    let local = maquinas.iter().position(|m| m.ssh.is_none());
    let (tx, rx) = async_channel::unbounded::<Evento>();
    let enlaces: Vec<Enlace> =
        maquinas.iter().enumerate().map(|(i, m)| conexion::conectar(i, m.clone(), tx.clone())).collect();
    let n = maquinas.len();
    let estado = Rc::new(RefCell::new(App {
        maquinas,
        enlaces,
        estado_maquina: vec![Err("conectando…".into()); n],
        agentes: vec![Vec::new(); n],
        locales: vec![Vec::new(); n],
        terminales: HashMap::new(),
        seleccion_pendiente: None,
        seleccion: None,
        reconstruyendo: Cell::new(false),
        actualizando: Cell::new(false),
        modelos_opencode: Rc::new(RefCell::new(Vec::new())),
        carpetas: None,
        detalles: HashMap::new(),
        pendientes: Vec::new(),
        proyectos: proyectos.into_iter().map(|(n, r, _)| (n, r)).collect(),
        local,
        ui,
    }));
    cargar_modelos(&estado);
    conectar_senales(&estado);
    reconstruir(&estado);
    estado.borrow().ui.ventana.present();

    let e = estado.clone();
    glib::spawn_future_local(async move {
        while let Ok(ev) = rx.recv().await {
            evento(&e, ev);
        }
    });

    // Refrescos periódicos: detalles del agente elegido, panel (tiempos) y pendientes.
    let e = estado.clone();
    glib::timeout_add_seconds_local(15, move || {
        panel::pedir_detalles(&e.borrow());
        panel::render(&e);
        glib::ControlFlow::Continue
    });
    let e = estado.clone();
    glib::timeout_add_seconds_local(60, move || {
        pedir_pendientes(&e.borrow());
        glib::ControlFlow::Continue
    });
}

fn pedir_pendientes(a: &App) {
    if let Some(m) = a.local {
        a.enlaces[m].enviar(&Cliente::Pendientes);
    }
}

/// Fondo negro puro (pantalla AMOLED): se activa creando `~/.config/pandacolmena/negro`.
pub fn negro_absoluto() -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::Path::new(&format!("{home}/.config/pandacolmena/negro")).exists()
}

/// Colores de estado y de contexto tomados de la paleta de Noctalia (los mismos de kitty).
fn estilos(proyectos: &[(String, regex::Regex, String)]) {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut c: HashMap<String, String> = HashMap::new();
    if let Ok(t) = std::fs::read_to_string(format!("{home}/.config/kitty/themes/noctalia.conf")) {
        for l in t.lines() {
            let mut p = l.split_whitespace();
            if let (Some(k), Some(v)) = (p.next(), p.next()) {
                c.insert(k.to_string(), v.to_string());
            }
        }
    }
    let col = |k: &str, def: &str| c.get(k).cloned().unwrap_or_else(|| def.to_string());
    let mut css = format!(
        "
        .punto {{ font-size: 9px; min-width: 14px; }}
        .trabajando {{ color: {azul}; }}
        .permiso {{ color: {ambar}; }}
        .pregunta {{ color: {morado}; }}
        .listo {{ color: {verde}; }}
        .iniciando {{ color: alpha(currentColor, 0.35); }}
        .terminado {{ color: {rojo}; }}
        .maquina {{ font-size: 0.72em; font-weight: 800; letter-spacing: 2px; opacity: 0.55;
                    margin: 14px 12px 4px 12px; }}
        .maquina-estado {{ font-size: 0.72em; opacity: 0.5; margin: 14px 12px 4px 0; }}
        .seccion {{ font-size: 0.72em; font-weight: 800; letter-spacing: 2px; opacity: 0.55; margin-top: 14px; }}
        row.agente {{ padding: 7px 6px; border-radius: 3px; border-left: 3px solid transparent; }}
        row.subagente {{ padding: 2px 6px 2px 30px; border-radius: 3px; }}
        .nombre {{ font-weight: 600; }}
        .detalle {{ font-size: 0.82em; opacity: 0.6; }}
        .mono {{ font-family: monospace; font-size: 0.82em; opacity: 0.75; }}
        .estado-txt {{ font-size: 0.78em; opacity: 0.7; }}
        .externo-txt {{ font-size: 0.7em; opacity: 0.5; border: 1px solid alpha(currentColor, 0.3);
                        border-radius: 3px; padding: 0 4px; }}
        .barra-permiso {{ background: alpha({ambar}, 0.14); padding: 8px 12px;
                          border-bottom: 1px solid alpha({ambar}, 0.35); }}
        .panel-detalles {{ padding: 4px 14px 14px 14px; }}
        .lado-derecho {{ border-left: 1px solid alpha(currentColor, 0.1); }}
        .pendientes {{ padding: 0 6px 8px 6px; border-top: 1px solid alpha(currentColor, 0.1); }}
        .pendiente {{ padding: 3px 6px; }}
        levelbar block.bajo {{ background-color: {verde}; }}
        levelbar block.alto {{ background-color: {ambar}; }}
        levelbar block.lleno {{ background-color: {rojo}; }}
        .vacio {{ opacity: 0.5; }}
        ",
        azul = col("color4", "#7aa2f7"),
        ambar = col("color3", "#e0af68"),
        morado = col("color5", "#bb9af7"),
        verde = col("color2", "#9ece6a"),
        rojo = col("color1", "#f7768e"),
    );
    if negro_absoluto() {
        // Pantalla AMOLED: fondos en negro puro (los píxeles quedan apagados).
        css += "
        :root { --window-bg-color: #000000; --view-bg-color: #000000; --headerbar-bg-color: #000000;
                --sidebar-bg-color: #000000; --secondary-sidebar-bg-color: #000000; --dialog-bg-color: #000000;
                --popover-bg-color: #000000; --thumbnail-bg-color: #000000; --headerbar-shade-color: transparent; }
        @define-color window_bg_color #000000;
        @define-color view_bg_color #000000;
        @define-color headerbar_bg_color #000000;
        @define-color sidebar_bg_color #000000;
        @define-color dialog_bg_color #000000;
        @define-color popover_bg_color #000000;
        window, headerbar, .sidebar-pane, .lado-derecho, scrolledwindow, list, listview, stack,
        .navigation-sidebar, vte-terminal { background-color: #000000; }
        ";
    }
    for (i, (_, _, color)) in proyectos.iter().enumerate() {
        css += &format!(".ctx-{i} {{ border-left-color: {color}; }} .ctx-{i}-txt {{ color: {color}; }}\n");
    }
    let p = gtk::CssProvider::new();
    p.load_from_string(&css);
    if let Some(d) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

fn construir(app: &adw::Application) -> Ui {
    // Barra lateral: agentes arriba, pendientes de mem abajo.
    let lista = gtk::ListBox::new();
    lista.add_css_class("navigation-sidebar");
    let desplazar = gtk::ScrolledWindow::builder()
        .child(&lista)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let pendientes = gtk::Box::new(gtk::Orientation::Vertical, 0);
    pendientes.add_css_class("pendientes");
    pendientes.set_visible(false);
    let desplazar_pend = gtk::ScrolledWindow::builder()
        .child(&pendientes)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(300)
        .build();
    let caja_lateral = gtk::Box::new(gtk::Orientation::Vertical, 0);
    caja_lateral.append(&desplazar);
    caja_lateral.append(&desplazar_pend);
    let cab_lateral = adw::HeaderBar::new();
    cab_lateral.set_show_end_title_buttons(false);
    cab_lateral.set_title_widget(Some(&adw::WindowTitle::new("PandaColmena", "")));
    let btn_nuevo = gtk::Button::from_icon_name("list-add-symbolic");
    btn_nuevo.set_tooltip_text(Some("Nuevo agente (Ctrl+Shift+T)"));
    btn_nuevo.set_action_name(Some("win.nuevo"));
    cab_lateral.pack_start(&btn_nuevo);
    let btn_mascota = gtk::MenuButton::builder().icon_name("face-smile-big-symbolic").tooltip_text("Mascota").build();
    cab_lateral.pack_end(&btn_mascota);
    // Solo se ve con alguna IA local cargada en la gráfica: la apaga y libera la VRAM.
    let btn_locales = gtk::Button::from_icon_name("system-shutdown-symbolic");
    btn_locales.add_css_class("error");
    btn_locales.set_visible(false);
    cab_lateral.pack_end(&btn_locales);
    let lateral = adw::ToolbarView::new();
    lateral.add_top_bar(&cab_lateral);
    lateral.set_content(Some(&caja_lateral));

    // Cabecera del contenido: modelo y effort (Claude), detalles y detener.
    let titulo = adw::WindowTitle::new("PandaColmena", "");
    let cab = adw::HeaderBar::new();
    cab.set_show_start_title_buttons(false);
    cab.set_title_widget(Some(&titulo));
    let cerrar = gtk::Button::from_icon_name("process-stop-symbolic");
    cerrar.set_tooltip_text(Some("Detener el agente"));
    cerrar.set_visible(false);
    let btn_panel = gtk::ToggleButton::new();
    btn_panel.set_icon_name("sidebar-show-right-symbolic");
    btn_panel.set_tooltip_text(Some("Detalles (Ctrl+Shift+I)"));
    btn_panel.set_action_name(Some("win.detalles"));
    cab.pack_end(&btn_panel);
    cab.pack_end(&cerrar);
    let renombrar = gtk::Button::from_icon_name("document-edit-symbolic");
    renombrar.set_tooltip_text(Some("Cambiar el nombre"));
    renombrar.set_visible(false);
    cab.pack_end(&renombrar);
    let nombres_modelos: Vec<&str> = MODELOS.iter().map(|m| m.0).collect();
    let modelo = gtk::DropDown::from_strings(&nombres_modelos);
    modelo.set_tooltip_text(Some("Modelo (/model)"));
    let esfuerzo = gtk::DropDown::from_strings(&ESFUERZOS);
    esfuerzo.set_tooltip_text(Some("Effort (/effort)"));
    let controles = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    controles.append(&modelo);
    controles.append(&esfuerzo);
    controles.set_visible(false);
    cab.pack_start(&controles);

    let permiso_texto = gtk::Label::builder().xalign(0.0).hexpand(true).wrap(true).build();
    let rechazar = gtk::Button::with_label("Rechazar");
    let permiso_siempre = gtk::Button::with_label("Siempre");
    let aprobar = gtk::Button::with_label("Aprobar");
    aprobar.add_css_class("suggested-action");
    rechazar.set_action_name(Some("win.rechazar"));
    permiso_siempre.set_action_name(Some("win.siempre"));
    aprobar.set_action_name(Some("win.aprobar"));
    let caja_permiso = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    caja_permiso.add_css_class("barra-permiso");
    caja_permiso.append(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
    caja_permiso.append(&permiso_texto);
    caja_permiso.append(&rechazar);
    caja_permiso.append(&permiso_siempre);
    caja_permiso.append(&aprobar);
    let permiso = gtk::Revealer::builder().child(&caja_permiso).reveal_child(false).build();

    let pila = gtk::Stack::new();
    pila.set_transition_type(gtk::StackTransitionType::Crossfade);
    pila.set_hexpand(true);
    let vacio = adw::StatusPage::builder()
        .icon_name("utilities-terminal-symbolic")
        .title("PandaColmena")
        .description("Elige un agente a la izquierda o crea uno nuevo con Ctrl+Shift+T.")
        .build();
    pila.add_named(&vacio, Some("vacio"));
    let externo_ir = gtk::Button::with_label("Ir a su ventana");
    externo_ir.add_css_class("pill");
    externo_ir.set_halign(gtk::Align::Center);
    let externo = adw::StatusPage::builder().icon_name("utilities-terminal-symbolic").child(&externo_ir).build();
    pila.add_named(&externo, Some("externo"));

    // Panel de detalles a la derecha.
    let detalles = gtk::Box::new(gtk::Orientation::Vertical, 4);
    detalles.add_css_class("panel-detalles");
    let panel = gtk::ScrolledWindow::builder()
        .child(&detalles)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .width_request(220)
        .visible(false)
        .build();
    panel.add_css_class("lado-derecho");

    // Anchos guardados de la barra lateral y del panel de detalles (se arrastran con el mouse).
    let (ancho_lateral, ancho_detalles) = anchos_guardados();
    let centro = gtk::Paned::new(gtk::Orientation::Horizontal);
    // La mascota de Claude, animada encima de la terminal.
    let mascota = mascota::Mascota::nueva();
    let sobre_pila = gtk::Overlay::new();
    sobre_pila.set_child(Some(&pila));
    sobre_pila.add_overlay(&mascota.imagen);
    centro.set_start_child(Some(&sobre_pila));
    centro.set_end_child(Some(&panel));
    centro.set_resize_end_child(false);
    centro.set_shrink_end_child(false);
    centro.set_shrink_start_child(false);
    centro.set_vexpand(true);
    let divisor_detalles = centro.clone();
    // La posición del divisor derecho se mide desde la izquierda: se ajusta al mostrar el panel.
    divisor_detalles.set_widget_name(&ancho_detalles.to_string());
    let cuerpo = gtk::Box::new(gtk::Orientation::Vertical, 0);
    cuerpo.append(&permiso);
    cuerpo.append(&centro);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&cuerpo));
    let contenido = adw::ToolbarView::new();
    contenido.add_top_bar(&cab);
    contenido.set_content(Some(&toasts));

    lateral.set_size_request(180, -1);
    let divisor = gtk::Paned::new(gtk::Orientation::Horizontal);
    divisor.set_start_child(Some(&lateral));
    divisor.set_end_child(Some(&contenido));
    divisor.set_resize_start_child(false);
    divisor.set_shrink_start_child(false);
    divisor.set_shrink_end_child(false);
    divisor.set_position(ancho_lateral);

    let ventana = adw::ApplicationWindow::builder()
        .application(app)
        .title("PandaColmena")
        .default_width(1280)
        .default_height(820)
        .content(&divisor)
        .build();

    Ui {
        app: app.clone(),
        ventana,
        lista,
        pila,
        titulo,
        divisor,
        divisor_detalles,
        toasts,
        permiso,
        permiso_texto,
        permiso_siempre,
        cerrar,
        renombrar,
        mascota,
        btn_mascota,
        btn_locales,
        detalles,
        panel,
        pendientes,
        controles,
        modelo,
        esfuerzo,
        externo,
        externo_ir,
    }
}

fn ruta_anchos() -> String {
    format!("{}/.config/pandacolmena/ventana", std::env::var("HOME").unwrap_or_default())
}

/// Ancho de la barra lateral y del panel de detalles (lo último que dejaste al arrastrar).
fn anchos_guardados() -> (i32, i32) {
    let txt = std::fs::read_to_string(ruta_anchos()).unwrap_or_default();
    let valor = |k: &str, def: i32| {
        txt.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.trim_start_matches('=').trim().parse().ok()))
            .unwrap_or(def)
    };
    (valor("lateral", 320), valor("detalles", 320))
}

fn guardar_anchos(a: &App) {
    let lateral = a.ui.divisor.position();
    let detalles = if a.ui.panel.is_visible() {
        (a.ui.divisor_detalles.width() - a.ui.divisor_detalles.position()).max(220)
    } else {
        a.ui.divisor_detalles.widget_name().parse().unwrap_or(320)
    };
    let _ = std::fs::write(ruta_anchos(), format!("lateral={lateral}\ndetalles={detalles}\n"));
}

fn cargar_modelos(estado: &Rc_) {
    let modelos = estado.borrow().modelos_opencode.clone();
    let (tx, rx) = async_channel::bounded::<Vec<String>>(1);
    std::thread::spawn(move || {
        let salida = std::process::Command::new("opencode").arg("models").output();
        let lista = salida
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|l| l.starts_with("opencode-go/"))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let _ = tx.send_blocking(lista);
    });
    glib::spawn_future_local(async move {
        if let Ok(l) = rx.recv().await {
            *modelos.borrow_mut() = l;
        }
    });
}

fn conectar_senales(estado: &Rc_) {
    let ui_ventana = estado.borrow().ui.ventana.clone();
    let app = estado.borrow().ui.app.clone();

    // Elegir un agente en la barra lateral.
    let e = estado.clone();
    estado.borrow().ui.lista.connect_row_selected(move |_, fila| {
        if e.borrow().reconstruyendo.get() {
            return;
        }
        let Some(fila) = fila else { return };
        if let Some(clave) = clave_de(fila.widget_name().as_str()) {
            mostrar(&e, clave);
        }
    });

    let accion = |nombre: &str, f: Box<dyn Fn(&Rc_)>| {
        let a = gio::SimpleAction::new(nombre, None);
        let e = estado.clone();
        a.connect_activate(move |_, _| f(&e));
        ui_ventana.add_action(&a);
    };
    accion("nuevo", Box::new(|e| nuevo::dialogo(e)));
    accion("aprobar", Box::new(|e| responder(e, true, false)));
    accion("siempre", Box::new(|e| responder(e, true, true)));
    accion("rechazar", Box::new(|e| responder(e, false, false)));
    // Panel de detalles: se recuerda abierto o cerrado mientras dure la app.
    let detalles = gio::SimpleAction::new_stateful("detalles", None, &false.to_variant());
    let e = estado.clone();
    detalles.connect_activate(move |a, _| {
        let abierto = !a.state().and_then(|v| v.get::<bool>()).unwrap_or(false);
        a.set_state(&abierto.to_variant());
        {
            let x = e.borrow();
            let d = &x.ui.divisor_detalles;
            if abierto {
                let ancho: i32 = d.widget_name().parse().unwrap_or(320);
                x.ui.panel.set_visible(true);
                d.set_position((d.width() - ancho).max(200));
            } else {
                d.set_widget_name(&(d.width() - d.position()).max(220).to_string());
                x.ui.panel.set_visible(false);
            }
        }
        panel::pedir_detalles(&e.borrow());
        panel::render(&e);
    });
    ui_ventana.add_action(&detalles);
    // Al cerrar se guardan los anchos que dejaste.
    let e = estado.clone();
    ui_ventana.connect_close_request(move |_| {
        guardar_anchos(&e.borrow());
        glib::Propagation::Proceed
    });
    // Con Ctrl+Shift (como las terminales): Ctrl+N, Ctrl+I… siguen llegando al programa del agente.
    app.set_accels_for_action("win.nuevo", &["<Ctrl><Shift>t"]);
    app.set_accels_for_action("win.detalles", &["<Ctrl><Shift>i"]);
    app.set_accels_for_action("win.aprobar", &["<Ctrl><Shift>y"]);
    app.set_accels_for_action("win.rechazar", &["<Ctrl><Shift>n"]);

    let b = estado.borrow().ui.btn_mascota.clone();
    mascota::menu(estado, &b);
    let e = estado.clone();
    estado.borrow().ui.btn_locales.connect_clicked(move |_| apagar_locales(&e));

    // Detener o cerrar (con confirmación si hay algo corriendo); al terminar sale de la lista.
    let e = estado.clone();
    estado.borrow().ui.cerrar.connect_clicked(move |_| cerrar_agente(&e));
    let e = estado.clone();
    estado.borrow().ui.renombrar.connect_clicked(move |_| renombrar_agente(&e));

    // Modelo y effort de Claude: escriben /model y /effort en su terminal.
    let e = estado.clone();
    estado.borrow().ui.modelo.connect_selected_notify(move |d| {
        let a = e.borrow();
        if a.actualizando.get() {
            return;
        }
        if let Some((m, id)) = a.seleccion {
            let texto = format!("/model {}", MODELOS[d.selected() as usize].1);
            a.enlaces[m].enviar(&Cliente::Comando { id, texto });
        }
    });
    let e = estado.clone();
    estado.borrow().ui.esfuerzo.connect_selected_notify(move |d| {
        let a = e.borrow();
        if a.actualizando.get() {
            return;
        }
        if let Some((m, id)) = a.seleccion {
            let texto = format!("/effort {}", ESFUERZOS[d.selected() as usize]);
            a.enlaces[m].enviar(&Cliente::Comando { id, texto });
        }
    });

    // Sesión externa: llevar a su ventana (solo en este equipo).
    let e = estado.clone();
    estado.borrow().ui.externo_ir.connect_clicked(move |_| {
        let a = e.borrow();
        if let Some(pid) = a.seleccion.and_then(|c| agente(&a, c)).and_then(|x| x.pid) {
            enfocar_ventana(pid);
        }
    });

    // Clic en una notificación: ir a ese agente.
    let ir = gio::SimpleAction::new("ir", Some(&glib::VariantType::new("(uu)").unwrap()));
    let e = estado.clone();
    ir.connect_activate(move |_, p| {
        if let Some((m, id)) = p.and_then(|v| v.get::<(u32, u32)>()) {
            e.borrow().ui.ventana.present();
            mostrar(&e, (m as usize, id));
            reconstruir(&e);
        }
    });
    app.add_action(&ir);
}

/// Muestra el botón de apagar las IA locales solo si hay alguna cargada en una gráfica.
fn actualizar_locales(estado: &Rc_) {
    let a = estado.borrow();
    let partes: Vec<String> = a
        .locales
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.is_empty())
        .map(|(m, l)| format!("{}: {}", a.maquinas[m].nombre, l.join(", ")))
        .collect();
    a.ui.btn_locales.set_visible(!partes.is_empty());
    a.ui.btn_locales.set_tooltip_text(Some(&format!("Apagar las IA locales y liberar la gráfica ({})", partes.join(" · "))));
}

fn apagar_locales(estado: &Rc_) {
    let a = estado.borrow();
    let modelos: Vec<String> = a
        .locales
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.is_empty())
        .map(|(m, l)| format!("{} en {}", l.join(", "), a.maquinas[m].nombre))
        .collect();
    let n = a.agentes.iter().flatten().filter(|g| g.tipo == Tipo::HackIA && !matches!(g.estado, Estado::Terminado { .. })).count();
    let mut cuerpo = format!("Se descarga de la gráfica: {}.", modelos.join("; "));
    if n > 0 {
        cuerpo += &format!(" Se cierran {n} agente{} HackIA.", if n == 1 { "" } else { "s" });
    }
    let d = adw::AlertDialog::new(Some("¿Apagar las IA locales?"), Some(&cuerpo));
    d.add_responses(&[("cancelar", "Cancelar"), ("apagar", "Apagar")]);
    d.set_response_appearance("apagar", adw::ResponseAppearance::Destructive);
    d.set_default_response(Some("apagar"));
    let enlaces: Vec<_> = a.enlaces.clone();
    d.connect_response(None, move |_, r| {
        if r == "apagar" {
            for enl in &enlaces {
                enl.enviar(&Cliente::ApagarLocales);
            }
        }
    });
    let v = a.ui.ventana.clone();
    drop(a);
    d.present(Some(&v));
}

fn renombrar_agente(estado: &Rc_) {
    let a = estado.borrow();
    let Some(clave) = a.seleccion else { return };
    let Some(ag) = agente(&a, clave) else { return };
    let actual = ag.titulo.as_deref().filter(|_| ag.externo).unwrap_or(&ag.nombre).to_string();
    let enlace = a.enlaces[clave.0].clone();
    let d = adw::AlertDialog::new(Some("Cambiar el nombre"), None);
    let entrada = gtk::Entry::builder().text(&actual).activates_default(true).build();
    d.set_extra_child(Some(&entrada));
    d.add_responses(&[("cancelar", "Cancelar"), ("ok", "Cambiar")]);
    d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    d.set_default_response(Some("ok"));
    let id = clave.1;
    let e2 = entrada.clone();
    d.connect_response(None, move |_, r| {
        let nombre = e2.text().trim().to_string();
        if r == "ok" && !nombre.is_empty() && nombre != actual {
            enlace.enviar(&Cliente::Renombrar { id, nombre });
        }
    });
    let v = a.ui.ventana.clone();
    drop(a);
    d.present(Some(&v));
    entrada.grab_focus();
    entrada.select_region(0, -1);
}

fn cerrar_agente(estado: &Rc_) {
    let a = estado.borrow();
    let Some(clave) = a.seleccion else { return };
    let Some(ag) = agente(&a, clave) else { return };
    let enlace = a.enlaces[clave.0].clone();
    if matches!(ag.estado, Estado::Terminado { .. }) {
        enlace.enviar(&Cliente::Terminar { id: clave.1 });
        return;
    }
    let (titulo, cuerpo) = if ag.externo {
        (
            "¿Cerrar esta sesión de Claude?",
            format!(
                "Se cierra el proceso de Claude en {}. La conversación queda guardada y puedes reanudarla.",
                a.maquinas[clave.0].nombre
            ),
        )
    } else {
        if ag.estado == Estado::Dormido {
            ("¿Quitar de la lista?", "Está guardado (sin proceso). Su conversación queda guardada y puedes reanudarla desde las sesiones recientes.".to_string())
        } else {
            ("¿Detener el agente?", "Se cierra su proceso. Si es Claude, la conversación queda guardada y puedes reanudarla.".to_string())
        }
    };
    let d = adw::AlertDialog::new(Some(titulo), Some(&cuerpo));
    d.add_responses(&[("cancelar", "Cancelar"), ("cerrar", "Cerrar")]);
    d.set_response_appearance("cerrar", adw::ResponseAppearance::Destructive);
    d.set_default_response(Some("cerrar"));
    let id = clave.1;
    d.connect_response(None, move |_, r| {
        if r == "cerrar" {
            enlace.enviar(&Cliente::Terminar { id });
        }
    });
    let v = a.ui.ventana.clone();
    drop(a);
    d.present(Some(&v));
}

/// Enfoca la ventana de Hyprland que contiene al proceso (sube por los procesos padre).
fn enfocar_ventana(pid: u32) {
    std::thread::spawn(move || {
        let Ok(o) = std::process::Command::new("hyprctl").args(["clients", "-j"]).output() else { return };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else { return };
        let ventanas: HashMap<u64, String> = v
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(|c| Some((c["pid"].as_u64()?, c["address"].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let mut p = pid as u64;
        for _ in 0..15 {
            if let Some(dir) = ventanas.get(&p) {
                let _ = std::process::Command::new("hyprctl")
                    .args(["dispatch", &format!("hl.dsp.focus({{ window = \"address:{dir}\" }})")])
                    .output();
                return;
            }
            let Ok(st) = std::fs::read_to_string(format!("/proc/{p}/status")) else { return };
            match st.lines().find_map(|l| l.strip_prefix("PPid:")).and_then(|x| x.trim().parse().ok()) {
                Some(pp) if pp > 1 => p = pp,
                _ => return,
            }
        }
    });
}

fn clave_de(nombre: &str) -> Option<(usize, u32)> {
    let (m, id) = nombre.split_once(':')?;
    Some((m.parse().ok()?, id.parse().ok()?))
}

pub fn agente(app: &App, (m, id): (usize, u32)) -> Option<&Agente> {
    app.agentes.get(m)?.iter().find(|a| a.id == id)
}

fn responder(estado: &Rc_, aprobar: bool, siempre: bool) {
    let a = estado.borrow();
    if let Some((m, id)) = a.seleccion {
        if agente(&a, (m, id)).is_some_and(|x| x.estado == Estado::Permiso && !x.externo) {
            a.enlaces[m].enviar(&Cliente::Responder { id, aprobar, siempre });
        }
    }
}

fn clase_estado(e: &Estado) -> &'static str {
    match e {
        Estado::Iniciando => "iniciando",
        Estado::Trabajando => "trabajando",
        Estado::Permiso => "permiso",
        Estado::Pregunta => "pregunta",
        Estado::Listo => "listo",
        Estado::Terminado { .. } => "terminado",
        Estado::Dormido | Estado::Desconocido => "iniciando",
    }
}

pub fn corto(carpeta: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match carpeta.strip_prefix(&home) {
        Some("") => "~".into(),
        Some(r) => format!("~{r}"),
        None => carpeta.to_string(),
    }
}

fn modelo_corto(m: &str) -> String {
    m.rsplit('/').next().unwrap_or(m).to_string()
}

/// Rehace la barra lateral con el estado actual (conserva la selección).
fn reconstruir(estado: &Rc_) {
    let a = estado.borrow();
    a.reconstruyendo.set(true);
    let lista = &a.ui.lista;
    while let Some(f) = lista.first_child() {
        lista.remove(&f);
    }
    let mut seleccionada = None;
    for (m, maq) in a.maquinas.iter().enumerate() {
        let cab = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let nombre = gtk::Label::builder().label(maq.nombre.to_uppercase()).xalign(0.0).hexpand(true).build();
        nombre.add_css_class("maquina");
        let est = gtk::Label::new(Some(match &a.estado_maquina[m] {
            Ok(_) => "",
            Err(e) => e.as_str(),
        }));
        est.add_css_class("maquina-estado");
        est.set_ellipsize(gtk::pango::EllipsizeMode::End);
        cab.append(&nombre);
        cab.append(&est);
        let fila = gtk::ListBoxRow::builder().child(&cab).selectable(false).activatable(false).build();
        lista.append(&fila);

        if a.agentes[m].is_empty() && a.estado_maquina[m].is_ok() {
            let l = gtk::Label::builder().label("Sin agentes").xalign(0.0).margin_start(14).build();
            l.add_css_class("detalle");
            lista.append(&gtk::ListBoxRow::builder().child(&l).selectable(false).activatable(false).build());
        }
        for ag in &a.agentes[m] {
            let fila = fila_agente(&a, m, ag);
            lista.append(&fila);
            if a.seleccion == Some((m, ag.id)) {
                seleccionada = Some(fila.clone());
            }
            for s in &ag.subagentes {
                lista.append(&fila_subagente(s));
            }
        }
    }
    if let Some(f) = seleccionada {
        lista.select_row(Some(&f));
    }
    a.reconstruyendo.set(false);
    drop(a);
    actualizar_cabecera(estado);
    panel::render(estado);
}

fn fila_agente(a: &App, m: usize, ag: &Agente) -> gtk::ListBoxRow {
    let punto = gtk::Label::new(Some("●"));
    punto.add_css_class("punto");
    punto.add_css_class(clase_estado(&ag.estado));
    punto.set_valign(gtk::Align::Start);
    punto.set_margin_top(3);

    let nombre_txt = ag.titulo.as_deref().filter(|_| ag.externo).unwrap_or(&ag.nombre);
    let nombre =
        gtk::Label::builder().label(nombre_txt).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
    nombre.add_css_class("nombre");
    let mut det = vec![match ag.tipo {
        Tipo::Claude => "Claude".to_string(),
        Tipo::OpenCode => "OpenCode".into(),
        Tipo::Terminal => "Terminal".into(),
        Tipo::HackIA => "HackIA".into(),
    }];
    if let Some(mo) = &ag.modelo {
        det.push(modelo_corto(mo));
    }
    det.push(corto(&ag.carpeta));
    let detalle =
        gtk::Label::builder().label(det.join(" · ")).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
    detalle.add_css_class("detalle");
    let textos = gtk::Box::new(gtk::Orientation::Vertical, 1);
    textos.set_hexpand(true);
    textos.append(&nombre);
    textos.append(&detalle);

    let derecha = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let estado = gtk::Label::new(Some(ag.estado.texto()));
    estado.add_css_class("estado-txt");
    estado.add_css_class(clase_estado(&ag.estado));
    estado.set_halign(gtk::Align::End);
    derecha.append(&estado);
    if ag.externo {
        let x = gtk::Label::new(Some("fuera"));
        x.add_css_class("externo-txt");
        x.set_halign(gtk::Align::End);
        x.set_tooltip_text(Some("Sesión abierta fuera de PandaColmena"));
        derecha.append(&x);
    }

    let caja = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    caja.append(&punto);
    caja.append(&textos);
    caja.append(&derecha);
    let fila = gtk::ListBoxRow::builder().child(&caja).build();
    fila.add_css_class("agente");
    if let Some((nombre, i)) = a.contexto(ag) {
        fila.add_css_class(&format!("ctx-{i}"));
        fila.set_tooltip_text(Some(&nombre));
    }
    fila.set_widget_name(&format!("{m}:{}", ag.id));
    fila
}

fn fila_subagente(s: &pandacolmena_proto::Subagente) -> gtk::ListBoxRow {
    let punto = gtk::Label::new(Some(if s.activo { "●" } else { "○" }));
    punto.add_css_class("punto");
    punto.add_css_class(if s.activo { "trabajando" } else { "iniciando" });
    let texto = if s.descripcion.is_empty() { s.tipo.clone() } else { format!("{} · {}", s.tipo, s.descripcion) };
    let l = gtk::Label::builder()
        .label(texto)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .hexpand(true)
        .build();
    l.add_css_class("detalle");
    let caja = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    caja.append(&punto);
    caja.append(&l);
    let fila = gtk::ListBoxRow::builder().child(&caja).selectable(false).activatable(false).build();
    fila.add_css_class("subagente");
    fila
}

/// Muestra el agente: su terminal (se crea y se adjunta la primera vez) o, si es una sesión
/// externa, su ficha.
fn mostrar(estado: &Rc_, clave: (usize, u32)) {
    let mut a = estado.borrow_mut();
    let Some(ag) = agente(&a, clave).cloned() else { return };
    // La terminal que deja de verse se suelta: así otra pantalla (el celular) puede usar su
    // tamaño, y al volver se adjunta de nuevo con todo lo que mostró.
    if let Some(previa) = a.seleccion.filter(|p| *p != clave) {
        if let Some(t) = a.terminales.remove(&previa) {
            a.ui.pila.remove(&t);
            if let Some(enl) = a.enlaces.get(previa.0) {
                enl.enviar(&Cliente::Soltar { id: previa.1 });
            }
        }
    }
    a.seleccion = Some(clave);
    if ag.externo {
        a.ui.externo.set_title(ag.titulo.as_deref().unwrap_or(&ag.nombre));
        let local = a.local == Some(clave.0);
        a.ui.externo.set_description(Some(&format!(
            "Sesión de Claude Code abierta fuera de PandaColmena, en {} ({}). Aquí ves su estado, \
             sus subagentes y sus detalles; se maneja desde su propia ventana.",
            a.maquinas[clave.0].nombre,
            corto(&ag.carpeta)
        )));
        a.ui.externo_ir.set_visible(local && ag.pid.is_some());
        a.ui.pila.set_visible_child_name("externo");
    } else {
        let nombre = format!("{}:{}", clave.0, clave.1);
        if !a.terminales.contains_key(&clave) {
            let t = terminal::nueva(a.enlaces[clave.0].clone(), clave.1);
            a.ui.pila.add_named(&t, Some(&nombre));
            a.terminales.insert(clave, t);
        }
        a.ui.pila.set_visible_child_name(&nombre);
        if let Some(t) = a.terminales.get(&clave) {
            // El foco cuando ya está a la vista (recién creada todavía no se puede enfocar).
            let tw = t.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(t) = tw.upgrade() {
                    t.grab_focus();
                }
            });
        }
    }
    panel::pedir_detalles(&a);
    drop(a);
    actualizar_cabecera(estado);
    panel::render(estado);
}

fn actualizar_cabecera(estado: &Rc_) {
    let a = estado.borrow();
    let ui = &a.ui;
    let Some(clave) = a.seleccion else {
        ui.titulo.set_title("PandaColmena");
        ui.titulo.set_subtitle("");
        ui.permiso.set_reveal_child(false);
        ui.cerrar.set_visible(false);
        ui.renombrar.set_visible(false);
        ui.mascota.mostrar(None);
        ui.controles.set_visible(false);
        return;
    };
    let Some(ag) = agente(&a, clave) else {
        ui.permiso.set_reveal_child(false);
        ui.controles.set_visible(false);
        return;
    };
    ui.titulo.set_title(ag.titulo.as_deref().filter(|_| ag.externo).unwrap_or(&ag.nombre));
    let mut sub = vec![a.maquinas[clave.0].nombre.clone(), ag.estado.texto().to_string()];
    if let Some(m) = &ag.modelo {
        sub.push(modelo_corto(m));
    }
    ui.titulo.set_subtitle(&sub.join(" · "));
    let terminado = matches!(ag.estado, Estado::Terminado { .. });
    ui.cerrar.set_visible(true);
    ui.renombrar.set_visible(true);
    ui.mascota.mostrar(ag.mascota.as_ref().filter(|_| !ag.externo).map(|m| (m.num, m.shiny)));
    ui.cerrar.set_icon_name(if terminado { "user-trash-symbolic" } else { "process-stop-symbolic" });
    ui.cerrar.set_tooltip_text(Some(if terminado {
        "Quitar de la lista"
    } else if ag.externo {
        "Cerrar esta sesión de Claude"
    } else {
        "Detener el agente"
    }));

    // Selectores de modelo y effort: reflejan lo que informa la sesión, sin reenviar nada.
    let controlable = panel::controlable(ag);
    ui.controles.set_visible(controlable);
    if controlable {
        a.actualizando.set(true);
        if let Some(m) = ag.modelo.as_deref().map(str::to_lowercase) {
            if let Some(i) = MODELOS.iter().position(|(_, k)| m.contains(k)) {
                ui.modelo.set_selected(i as u32);
            }
        }
        if let Some(i) = ag.esfuerzo.as_deref().and_then(|e| ESFUERZOS.iter().position(|x| *x == e)) {
            ui.esfuerzo.set_selected(i as u32);
        }
        a.actualizando.set(false);
    }

    match (&ag.estado, &ag.permiso) {
        (Estado::Permiso, p) if !ag.externo => {
            let txt = p
                .as_ref()
                .map(|p| {
                    format!("<b>{}</b>  {}", glib::markup_escape_text(&p.accion), glib::markup_escape_text(&p.detalle))
                })
                .unwrap_or_else(|| "<b>Pide permiso</b>".into());
            ui.permiso_texto.set_markup(&txt);
            ui.permiso_siempre.set_visible(ag.tipo == Tipo::OpenCode);
            ui.permiso.set_reveal_child(true);
        }
        _ => ui.permiso.set_reveal_child(false),
    }
}

fn evento(estado: &Rc_, ev: Evento) {
    match ev {
        Evento::Datos(m, id, bytes) => {
            if let Some(t) = estado.borrow().terminales.get(&(m, id)) {
                t.feed(&bytes);
                if bytes.windows(5).any(|w| w == b"\x1b]52;") {
                    terminal::portapapeles_osc52(t, &bytes);
                }
            }
        }
        Evento::Conectada(m, host) => {
            estado.borrow_mut().estado_maquina[m] = Ok(host);
            if estado.borrow().local == Some(m) {
                pedir_pendientes(&estado.borrow());
            }
            reconstruir(estado);
        }
        Evento::Caida(m, motivo) => {
            {
                let mut a = estado.borrow_mut();
                a.estado_maquina[m] = Err(motivo);
                a.agentes[m].clear();
                a.locales[m].clear();
                // Las terminales se vuelven a adjuntar al reconectar.
                let claves: Vec<_> = a.terminales.keys().filter(|k| k.0 == m).copied().collect();
                for k in claves {
                    if let Some(t) = a.terminales.remove(&k) {
                        a.ui.pila.remove(&t);
                    }
                }
                if a.seleccion.is_some_and(|s| s.0 == m) {
                    // Se vuelve a abrir solo cuando el equipo reconecte.
                    a.seleccion_pendiente = a.seleccion;
                    a.seleccion = None;
                    a.ui.pila.set_visible_child_name("vacio");
                }
            }
            reconstruir(estado);
            actualizar_locales(estado);
        }
        Evento::Mensaje(m, Servidor::Agentes { lista }) => {
            {
                let mut a = estado.borrow_mut();
                // Quita terminales de agentes que ya no existen.
                let vivos: Vec<u32> = lista.iter().map(|x| x.id).collect();
                let sobran: Vec<_> =
                    a.terminales.keys().filter(|k| k.0 == m && !vivos.contains(&k.1)).copied().collect();
                for k in sobran {
                    if let Some(t) = a.terminales.remove(&k) {
                        a.ui.pila.remove(&t);
                    }
                }
                if a.seleccion.is_some_and(|s| s.0 == m && !vivos.contains(&s.1)) {
                    a.seleccion = None;
                    a.ui.pila.set_visible_child_name("vacio");
                }
                a.agentes[m] = lista;
            }
            reconstruir(estado);
            // Reconectó el equipo del agente que mirabas: se vuelve a abrir.
            let pendiente = estado.borrow().seleccion_pendiente.filter(|p| p.0 == m);
            if let Some(p) = pendiente {
                estado.borrow_mut().seleccion_pendiente = None;
                if agente(&estado.borrow(), p).is_some() {
                    mostrar(estado, p);
                }
            }
        }
        Evento::Mensaje(_, Servidor::Modelos { .. }) => {}
        Evento::Mensaje(_, Servidor::Conversacion { .. }) => {}
        Evento::Mensaje(_, Servidor::Pantalla { .. })
        | Evento::Mensaje(_, Servidor::Historial { .. })
        | Evento::Mensaje(_, Servidor::ArchivoGuardado { .. })
        | Evento::Mensaje(_, Servidor::Uso { .. }) => {}
        Evento::Mensaje(m, Servidor::Tamano { id, cols, filas }) => {
            // Otra pantalla (el celular) tomó la terminal con otro tamaño: se limpia la pantalla
            // para que el agente se redibuje a ese tamaño sin dejar restos del anterior.
            if let Some(t) = estado.borrow().terminales.get(&(m, id)) {
                let tam = (cols as i64, filas as i64);
                // El eco de lo que pidió esta misma terminal no limpia nada; y nunca se borra el
                // historial (\e[3J), solo la pantalla visible.
                if tam != terminal::ultimo_tamano(t) && (t.column_count(), t.row_count()) != tam {
                    t.feed(b"\x1b[H\x1b[2J");
                }
            }
        }
        Evento::Mensaje(m, Servidor::Enrutado { explicacion }) => {
            let a = estado.borrow();
            let t = adw::Toast::new(&format!("Enrutador ({}): {explicacion}", a.maquinas[m].nombre));
            t.set_timeout(8);
            a.ui.toasts.add_toast(t);
        }
        Evento::Mensaje(m, Servidor::Locales { modelos }) => {
            if let Some(l) = estado.borrow_mut().locales.get_mut(m) {
                *l = modelos;
            }
            actualizar_locales(estado);
        }
        Evento::Mensaje(m, Servidor::Carpetas { ruta, hijas }) => {
            let f = estado.borrow().carpetas.clone();
            if let Some(f) = f {
                f(m, ruta, hijas);
            }
        }
        Evento::Mensaje(m, Servidor::Detalles { id, detalles }) => {
            estado.borrow_mut().detalles.insert((m, id), detalles);
            if estado.borrow().seleccion == Some((m, id)) {
                panel::render(estado);
            }
        }
        Evento::Mensaje(_, Servidor::Pendientes { lista }) => {
            estado.borrow_mut().pendientes = lista;
            panel::render_pendientes(estado);
        }
        Evento::Mensaje(m, Servidor::Aviso { id, titulo, texto }) => avisar(estado, m, id, titulo, texto),
        Evento::Mensaje(m, Servidor::Error { texto }) if texto.starts_with("no se pudo reanudar") => {
            // Se quita su terminal: al volver a abrirlo se adjunta (y se intenta despertar) otra vez.
            let mut a = estado.borrow_mut();
            if let Some(clave) = a.seleccion.filter(|s| s.0 == m) {
                if let Some(t) = a.terminales.remove(&clave) {
                    a.ui.pila.remove(&t);
                }
                a.seleccion = None;
                a.ui.pila.set_visible_child_name("vacio");
            }
            let toast = adw::Toast::new(&format!("{}: {texto}", a.maquinas[m].nombre));
            a.ui.toasts.add_toast(toast);
        }
        Evento::Mensaje(m, Servidor::Error { texto }) => {
            let a = estado.borrow();
            let t = adw::Toast::new(&format!("{}: {texto}", a.maquinas[m].nombre));
            t.set_timeout(6);
            a.ui.toasts.add_toast(t);
        }
        Evento::Mensaje(_, Servidor::Bienvenida { .. }) => {}
    }
}

fn avisar(estado: &Rc_, m: usize, id: u32, titulo: String, texto: String) {
    let a = estado.borrow();
    let mirando_app = a.ui.ventana.is_active() && a.seleccion == Some((m, id));
    if mirando_app {
        return;
    }
    // Sesión externa: si su propia ventana está al frente, ya la estás mirando.
    let ag = agente(&a, (m, id));
    if let (Some(pid), true) = (ag.and_then(|x| x.pid), a.local == Some(m)) {
        if ventana_activa_contiene(pid) {
            return;
        }
    }
    let maquina = &a.maquinas[m].nombre;
    let contexto = ag.and_then(|x| a.contexto(x)).map(|(n, _)| format!(" · {n}")).unwrap_or_default();
    if a.ui.ventana.is_active() {
        let t = adw::Toast::new(&format!("{titulo} ({maquina})"));
        t.set_button_label(Some("Ir"));
        t.set_action_name(Some("app.ir"));
        t.set_action_target_value(Some(&(m as u32, id).to_variant()));
        a.ui.toasts.add_toast(t);
    } else {
        let n = gio::Notification::new(&titulo);
        let cuerpo = if texto.is_empty() { format!("{maquina}{contexto}") } else { format!("{maquina}{contexto} · {texto}") };
        n.set_body(Some(&cuerpo));
        n.set_default_action_and_target_value("app.ir", Some(&(m as u32, id).to_variant()));
        a.ui.app.send_notification(Some(&format!("agente-{m}-{id}")), &n);
    }
}

/// ¿La ventana activa de Hyprland contiene al proceso?
fn ventana_activa_contiene(pid: u32) -> bool {
    let Ok(o) = std::process::Command::new("hyprctl").args(["activewindow", "-j"]).output() else { return false };
    let Some(activa) = serde_json::from_slice::<serde_json::Value>(&o.stdout).ok().and_then(|v| v["pid"].as_u64())
    else {
        return false;
    };
    let mut p = pid as u64;
    for _ in 0..15 {
        if p == activa {
            return true;
        }
        let Ok(st) = std::fs::read_to_string(format!("/proc/{p}/status")) else { return false };
        match st.lines().find_map(|l| l.strip_prefix("PPid:")).and_then(|x| x.trim().parse().ok()) {
            Some(pp) if pp > 1 => p = pp,
            _ => return false,
        }
    }
    false
}
