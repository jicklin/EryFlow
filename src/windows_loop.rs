use eframe::{AppCreator, EframeWinitApplication, NativeOptions, UserEvent, egui::ViewportId};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, DeviceId, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

const BACKGROUND_INTERVAL: Duration = Duration::from_millis(350);
const MINIMUM_FRAME_INTERVAL: Duration = Duration::from_millis(20);

pub fn run_native(
    name: &str,
    options: NativeOptions,
    creator: AppCreator<'_>,
) -> anyhow::Result<()> {
    let event_loop = EventLoop::with_user_event().build()?;
    let root = Rc::new(Cell::new(None));
    let creation_error = Rc::new(Cell::new(None));
    let handle = root.clone();
    let failure = creation_error.clone();
    let wrapped = Box::new(move |creation: &eframe::CreationContext<'_>| {
        let app = creator(creation).inspect_err(|error| failure.set(Some(error.to_string())))?;
        handle.set(crate::tray::root_handle(creation).ok());
        Ok(app)
    });
    let app = eframe::create_native(name, options, wrapped, &event_loop);
    event_loop.run_app(&mut WindowsLoop {
        app,
        root,
        requested: None,
        last_update: None,
    })?;
    if let Some(error) = creation_error.take() {
        anyhow::bail!(error);
    }
    Ok(())
}

struct WindowsLoop<'a> {
    app: EframeWinitApplication<'a>,
    root: Rc<Cell<Option<isize>>>,
    requested: Option<Instant>,
    last_update: Option<Instant>,
}

impl WindowsLoop<'_> {
    fn hidden_root(&self) -> Option<WindowId> {
        self.root
            .get()
            .filter(|root| crate::tray::root_hidden(*root))
            .map(|root| WindowId::from(root as u64))
    }
}

impl ApplicationHandler<UserEvent> for WindowsLoop<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.app.resumed(event_loop);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.app.new_events(event_loop, cause);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.hidden_root() == Some(id) && matches!(event, WindowEvent::RedrawRequested) {
            self.last_update = Some(Instant::now());
            self.requested = None;
        }
        self.app.window_event(event_loop, id, event);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        if let UserEvent::RequestRepaint {
            viewport_id: ViewportId::ROOT,
            when,
            ..
        } = &event
            && self.hidden_root().is_some()
        {
            self.requested = Some(self.requested.map_or(*when, |previous| previous.min(*when)));
        }
        self.app.user_event(event_loop, event);
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        self.app.device_event(event_loop, id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.app.about_to_wait(event_loop);
        let Some(root) = self.hidden_root() else {
            self.requested = None;
            self.last_update = None;
            return;
        };
        let now = Instant::now();
        let next = self.last_update.map_or(now, |last| {
            let interval = last + BACKGROUND_INTERVAL;
            self.requested
                .unwrap_or(interval)
                .min(interval)
                .max(last + MINIMUM_FRAME_INTERVAL)
        });
        let wake = if next <= now {
            self.last_update = Some(now);
            self.requested = None;
            self.app
                .window_event(event_loop, root, WindowEvent::RedrawRequested);
            now + BACKGROUND_INTERVAL
        } else {
            next
        };
        let wake = match event_loop.control_flow() {
            ControlFlow::WaitUntil(deadline) if deadline > now => wake.min(deadline),
            _ => wake,
        };
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.app.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.app.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.app.memory_warning(event_loop);
    }
}
