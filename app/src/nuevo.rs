//! Diálogo "Nuevo agente": equipo, tipo, carpeta, modelo, tarea inicial y nombre.

use crate::App;
use adw::prelude::*;
use gtk::glib;
use pandacolmena_proto::{Cliente, Tipo};
use std::cell::RefCell;
use std::rc::Rc;

const TIPOS: [(Tipo, &str); 4] = [
    (Tipo::Claude, "Claude Code"),
    (Tipo::OpenCode, "OpenCode"),
    (Tipo::HackIA, "HackIA (IA local de ciberseguridad)"),
    (Tipo::Terminal, "Terminal"),
];
/// Modelos de hackia (Ollama de la torre): sec = Foundation-Sec de Cisco, el especialista.
const MODELOS_HACKIA: [&str; 5] = ["sec", "general", "coder", "vision", "auto"];
const MODELOS_CLAUDE: [&str; 4] = ["Predeterminado", "opus", "sonnet", "haiku"];

fn modelos(tipo: Tipo, opencode: &[String]) -> Vec<String> {
    match tipo {
        Tipo::Claude => MODELOS_CLAUDE.iter().map(|s| s.to_string()).collect(),
        Tipo::OpenCode => std::iter::once("Predeterminado".to_string()).chain(opencode.iter().cloned()).collect(),
        Tipo::Terminal => vec!["—".into()],
        Tipo::HackIA => MODELOS_HACKIA.iter().map(|s| s.to_string()).collect(),
    }
}

pub fn dialogo(estado: &Rc<RefCell<App>>) {
    let a = estado.borrow();

    let maquina = adw::ComboRow::builder().title("Equipo").build();
    let nombres: Vec<&str> = a.maquinas.iter().map(|m| m.nombre.as_str()).collect();
    maquina.set_model(Some(&gtk::StringList::new(&nombres)));

    let tipo = adw::ComboRow::builder().title("Agente").build();
    let tipos: Vec<&str> = TIPOS.iter().map(|t| t.1).collect();
    tipo.set_model(Some(&gtk::StringList::new(&tipos)));

    let modelo = adw::ComboRow::builder().title("Modelo").enable_search(true).build();
    let opencode = a.modelos_opencode.clone();
    let poner_modelos = {
        let modelo = modelo.clone();
        let opencode = opencode.clone();
        move |t: Tipo| {
            let l = modelos(t, &opencode.borrow());
            let refs: Vec<&str> = l.iter().map(String::as_str).collect();
            modelo.set_model(Some(&gtk::StringList::new(&refs)));
            modelo.set_sensitive(t != Tipo::Terminal);
        }
    };
    poner_modelos(Tipo::Claude);
    let pm = poner_modelos.clone();
    tipo.connect_selected_notify(move |c| pm(TIPOS[c.selected() as usize].0));

    // Carpeta: un menú que navega por las carpetas del equipo elegido (las lista su daemon).
    let elegida = Rc::new(RefCell::new(String::from("~")));
    let navegando = Rc::new(RefCell::new(String::from("~")));
    let carpeta = adw::ActionRow::builder().title("Carpeta").subtitle("~").build();
    let boton = gtk::MenuButton::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text("Elegir la carpeta")
        .valign(gtk::Align::Center)
        .build();
    boton.add_css_class("flat");
    carpeta.add_suffix(&boton);
    carpeta.set_activatable_widget(Some(&boton));
    let subir = gtk::Button::from_icon_name("go-up-symbolic");
    subir.set_tooltip_text(Some("Carpeta de arriba"));
    let inicio = gtk::Button::from_icon_name("user-home-symbolic");
    inicio.set_tooltip_text(Some("Carpeta personal"));
    let donde = gtk::Label::builder().label("~").xalign(0.0).hexpand(true).ellipsize(gtk::pango::EllipsizeMode::Start).build();
    donde.add_css_class("heading");
    let arriba = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    arriba.append(&subir);
    arriba.append(&inicio);
    arriba.append(&donde);
    let lista = gtk::ListBox::new();
    lista.set_selection_mode(gtk::SelectionMode::None);
    lista.add_css_class("navigation-sidebar");
    lista.set_placeholder(Some(&gtk::Label::new(Some("Sin subcarpetas"))));
    let desliz = gtk::ScrolledWindow::builder()
        .child(&lista)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(300)
        .min_content_width(340)
        .build();
    let usar = gtk::Button::with_label("Usar esta carpeta");
    usar.add_css_class("suggested-action");
    let caja = gtk::Box::new(gtk::Orientation::Vertical, 6);
    caja.append(&arriba);
    caja.append(&desliz);
    caja.append(&usar);
    let pop = gtk::Popover::builder().child(&caja).build();
    boton.set_popover(Some(&pop));
    let hijas_actuales: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let pedir = {
        let e = estado.clone();
        let maquina = maquina.clone();
        move |ruta: String| {
            if let Some(enl) = e.borrow().enlaces.get(maquina.selected() as usize) {
                enl.enviar(&Cliente::Carpetas { ruta });
            }
        }
    };
    {
        let (maquina, navegando, donde, lista, hijas) =
            (maquina.clone(), navegando.clone(), donde.clone(), lista.clone(), hijas_actuales.clone());
        let recibir: Rc<dyn Fn(usize, String, Vec<String>)> = Rc::new(move |m, ruta, nuevas| {
            if m != maquina.selected() as usize {
                return;
            }
            donde.set_label(&crate::corto(&ruta));
            *navegando.borrow_mut() = ruta;
            while let Some(f) = lista.row_at_index(0) {
                lista.remove(&f);
            }
            for h in &nuevas {
                let fila = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                fila.append(&gtk::Image::from_icon_name("folder-symbolic"));
                fila.append(&gtk::Label::builder().label(h).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build());
                lista.append(&fila);
            }
            *hijas.borrow_mut() = nuevas;
        });
        // Se suelta al cerrar el diálogo (más abajo).
        drop(a);
        estado.borrow_mut().carpetas = Some(recibir);
    }
    let a = estado.borrow();
    {
        let (pedir, navegando, hijas) = (pedir.clone(), navegando.clone(), hijas_actuales.clone());
        lista.connect_row_activated(move |_, fila| {
            let Some(h) = hijas.borrow().get(fila.index() as usize).cloned() else { return };
            let base = navegando.borrow().trim_end_matches('/').to_string();
            pedir(format!("{base}/{h}"));
        });
    }
    {
        let (pedir, navegando) = (pedir.clone(), navegando.clone());
        subir.connect_clicked(move |_| {
            let r = navegando.borrow().clone();
            let padre = std::path::Path::new(&r).parent().map(|p| p.to_string_lossy().to_string());
            if let Some(p) = padre {
                pedir(p);
            }
        });
    }
    {
        let pedir = pedir.clone();
        inicio.connect_clicked(move |_| pedir("~".into()));
    }
    {
        let (pedir, elegida) = (pedir.clone(), elegida.clone());
        pop.connect_show(move |_| pedir(elegida.borrow().clone()));
    }
    {
        let (elegida, navegando, carpeta, pop) = (elegida.clone(), navegando.clone(), carpeta.clone(), pop.clone());
        usar.connect_clicked(move |_| {
            let r = navegando.borrow().clone();
            carpeta.set_subtitle(&crate::corto(&r));
            *elegida.borrow_mut() = r;
            pop.popdown();
        });
    }
    {
        // Otro equipo, otras carpetas: se vuelve a la carpeta personal.
        let (elegida, carpeta) = (elegida.clone(), carpeta.clone());
        maquina.connect_selected_notify(move |_| {
            *elegida.borrow_mut() = "~".into();
            carpeta.set_subtitle("~");
        });
    }
    let tarea = adw::EntryRow::builder().title("Tarea inicial (opcional)").build();
    tarea.connect_changed(|r| r.remove_css_class("error"));
    // Enrutador: un modelo rápido lee la tarea y elige agente, modelo y effort.
    let auto = adw::SwitchRow::builder()
        .title("Elegir el modelo automáticamente")
        .subtitle("Según la tarea y tu uso de Claude")
        .active(true)
        .build();
    {
        let (tipo, modelo, tarea) = (tipo.clone(), modelo.clone(), tarea.clone());
        let ajustar = move |activo: bool| {
            tipo.set_sensitive(!activo);
            modelo.set_sensitive(!activo);
            tarea.set_title(if activo { "Tarea (con ella se elige el modelo)" } else { "Tarea inicial (opcional)" });
        };
        ajustar(true);
        auto.connect_active_notify(move |s| ajustar(s.is_active()));
    }
    let nombre = adw::EntryRow::builder().title("Nombre (opcional)").build();

    let grupo = adw::PreferencesGroup::new();
    for w in [maquina.upcast_ref::<gtk::Widget>(), auto.upcast_ref(), tipo.upcast_ref(), modelo.upcast_ref()] {
        grupo.add(w);
    }
    let grupo2 = adw::PreferencesGroup::new();
    for w in [carpeta.upcast_ref::<gtk::Widget>(), tarea.upcast_ref(), nombre.upcast_ref()] {
        grupo2.add(w);
    }
    let pagina = adw::PreferencesPage::new();
    pagina.add(&grupo);
    pagina.add(&grupo2);

    let lanzar = gtk::Button::with_label("Lanzar");
    lanzar.add_css_class("suggested-action");
    let cab = adw::HeaderBar::new();
    cab.pack_end(&lanzar);
    let vista = adw::ToolbarView::new();
    vista.add_top_bar(&cab);
    vista.set_content(Some(&pagina));

    let dialogo = adw::Dialog::builder().title("Nuevo agente").content_width(460).content_height(520).build();
    dialogo.set_child(Some(&vista));
    dialogo.set_default_widget(Some(&lanzar));

    let e = estado.clone();
    let d = dialogo.clone();
    lanzar.connect_clicked(move |boton| {
        let m = maquina.selected() as usize;
        let texto = |r: &adw::EntryRow| Some(r.text().to_string()).filter(|s| !s.trim().is_empty());
        if auto.is_active() {
            let Some(t) = texto(&tarea) else {
                tarea.add_css_class("error");
                tarea.grab_focus();
                return;
            };
            boton.set_sensitive(false);
            boton.set_label("Eligiendo…");
            let (e, d, carpeta, nombre) = (e.clone(), d.clone(), elegida.borrow().clone(), texto(&nombre));
            glib::spawn_future_local(async move {
                let cfg = crate::enrutador::configuracion();
                let (cfg2, t2) = (cfg.clone(), t.clone());
                let r = gtk::gio::spawn_blocking(move || crate::enrutador::clasificar(&cfg2, &t2))
                    .await
                    .unwrap_or_else(|_| Err("el clasificador se cayó".into()));
                let uso = crate::enrutador::uso_claude(&e.borrow().agentes);
                let (dec, aviso) = match r {
                    Ok((cat, motivo)) => {
                        let dec = crate::enrutador::decidir(&cfg, &cat, &motivo, uso);
                        let aviso = format!("Enrutador: {}", dec.explicacion);
                        (dec, aviso)
                    }
                    Err(err) => {
                        // Sin clasificación: lo seguro es Claude con su modelo por defecto.
                        let dec = crate::enrutador::Decision {
                            tipo: Tipo::Claude,
                            modelo: None,
                            esfuerzo: None,
                            explicacion: String::new(),
                        };
                        (dec, format!("Enrutador: {err}; se usa Claude por defecto"))
                    }
                };
                let msg = Cliente::Crear {
                    tipo: dec.tipo,
                    carpeta,
                    nombre,
                    modelo: dec.modelo,
                    tarea: Some(t),
                    reanudar: None,
                    esfuerzo: dec.esfuerzo,
                };
                let a = e.borrow();
                if let Some(enl) = a.enlaces.get(m) {
                    enl.enviar(&msg);
                }
                let toast = adw::Toast::new(&aviso);
                toast.set_timeout(8);
                a.ui.toasts.add_toast(toast);
                drop(a);
                d.close();
            });
            return;
        }
        let t = TIPOS[tipo.selected() as usize].0;
        let lista = modelos(t, &opencode.borrow());
        let mo = lista.get(modelo.selected() as usize).cloned().filter(|x| x != "Predeterminado" && x != "—");
        let msg = Cliente::Crear {
            tipo: t,
            carpeta: elegida.borrow().clone(),
            nombre: texto(&nombre),
            modelo: mo,
            tarea: texto(&tarea),
            reanudar: None,
            esfuerzo: None,
        };
        if let Some(enl) = e.borrow().enlaces.get(m) {
            enl.enviar(&msg);
        }
        d.close();
    });
    let e = estado.clone();
    dialogo.connect_closed(move |_| e.borrow_mut().carpetas = None);
    let ventana = a.ui.ventana.clone();
    drop(a);
    dialogo.present(Some(&ventana));
}
