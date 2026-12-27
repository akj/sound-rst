//! NVDA through its own controller client, which says when speech ends.
//!
//! `nvdaController_speakSsml`, called with `asynchronous` false, returns
//! `ERROR_SUCCESS` when the speech is completed and `ERROR_CANCELLED` when
//! it is cancelled (NVDA 2024.1 and later; older versions answer
//! `RPC_S_UNKNOWN_IF`). Each call waits on a thread of its own, so the
//! speech thread stays free to cancel it.
//!
//! NVDA carries out a cancel later, on its main thread, and since 2026.2 a
//! call can be cancelled as soon as it arrives. So a cancel still on its way
//! ends the next call, although NVDA then says that call's words. The game
//! therefore cancels only speech of its own that is not known to be over,
//! and lets the cancel reach NVDA before it calls again. What NVDA says by
//! itself is not cancelled: the game's words come after it.
//!
//! Up to 2026.1 it is the reverse: a cancel before a call does no harm, and
//! a call whose words are cancelled while they wait behind what NVDA says by
//! itself never returns. Nothing tells the version, so the game goes by what
//! happens to its calls ([`DirectSpeaker::cancels_first`]).

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Command, Link, Speaker, SpeechEnd};
use crate::log::Log;

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_CANCELLED: u32 = 1223;
/// What NVDA older than 2024.1 answers to `speakSsml`.
pub const RPC_S_UNKNOWN_IF: u32 = 1717;

/// The controller client NV Access ships since NVDA 2024.1, by its own
/// name. Tolk's older `nvdaControllerClient64.dll` lacks `speakSsml`.
#[cfg(windows)]
pub const CLIENT_DLL: &str = "nvdaControllerClient.dll";

/// While a cancelled call has not returned, the cancel is sent again this
/// often: a cancel that reached NVDA before the speech did cancels
/// nothing.
const RETRY: Duration = Duration::from_millis(100);
/// How long a request is given to reach NVDA and be carried out: a call is
/// not cancelled sooner after it is made, and after a cancel that no call
/// confirms, the next call waits this long. NVDA's main thread takes up its
/// queue within 10 ms (`PUMP_MAX_DELAY` in its `core.py`).
const SETTLE: Duration = Duration::from_millis(50);
/// A cancelled call that has not returned after this long is given up. NVDA
/// neither ends nor cancels it when its speech mode is off, nor, up to
/// 2026.1, when the cancel came before its words began, as when they waited
/// behind what NVDA was saying by itself. The next message waits this long.
const GRACE: Duration = Duration::from_millis(300);
/// With this many calls given up that have not returned, NVDA is not called
/// directly again: each keeps a thread waiting.
const MAX_ABANDONED: usize = 32;

/// The two calls of NVDA's controller client the game makes. The real one
/// is the DLL; tests use a fake.
pub trait Controller: Send + Sync {
    /// `nvdaController_speakSsml(ssml, SYMBOL_LEVEL_UNCHANGED,
    /// SPEECH_PRIORITY_NORMAL, FALSE)`: returns when the speech is
    /// completed or cancelled, with a Windows error code.
    fn speak_ssml(&self, ssml: &str) -> u32;
    /// `nvdaController_cancelSpeech()`. Called from another thread while
    /// `speak_ssml` waits. Returns `ERROR_SUCCESS` when NVDA has queued the
    /// cancel, which it carries out later.
    fn cancel_speech(&self) -> u32;
}

/// `text` as SSML: the characters XML gives a meaning escaped, those it
/// forbids made spaces. `None` when nothing would be said: NVDA never ends
/// an empty speech sequence.
pub fn ssml(text: &str) -> Option<String> {
    let mut body = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => body.push_str("&amp;"),
            '<' => body.push_str("&lt;"),
            '>' => body.push_str("&gt;"),
            '"' => body.push_str("&quot;"),
            '\'' => body.push_str("&apos;"),
            '\t' | '\n' | '\r' => body.push(c),
            '\u{0}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => body.push(' '),
            _ => body.push(c),
        }
    }
    (!body.trim().is_empty()).then(|| format!("<speak>{body}</speak>"))
}

/// A call to `speak_ssml` that has not returned.
struct Call {
    id: u64,
    text: String,
    made: Instant,
    cancel: Option<Cancel>,
}

/// The game no longer wants what a call says.
struct Cancel {
    since: Instant,
    /// When the cancel is sent to NVDA, for the first time or again.
    due: Instant,
}

/// Speech through NVDA's controller client, with another speaker (Tolk)
/// for what NVDA cannot take.
pub struct DirectSpeaker {
    nvda: Arc<dyn Controller>,
    fallback: Box<dyn Speaker>,
    link: Link,
    log: Log,
    /// False once NVDA is known not to take SSML: everything then goes
    /// to the fallback.
    direct: bool,
    calling: Option<Call>,
    /// The utterance to say once the current call has returned.
    next: Option<(u64, String)>,
    /// The game's last words may still be being said although no call waits
    /// for their end: the fallback said them, or their call was cancelled
    /// too early to tell why.
    untracked: bool,
    /// Cancel what NVDA says by itself before each call: true since a call
    /// never returned, as in older NVDA, until a call is cancelled as soon
    /// as it is made and no message follows at once, as in newer NVDA.
    cancels_first: bool,
    /// When a call was last cancelled as soon as it was made, if the game
    /// did not want that.
    ended_early: Option<Instant>,
    /// When the last cancel was sent that no cancelled call has confirmed:
    /// NVDA may not have carried it out yet.
    unconfirmed: Option<Instant>,
    /// The calls given up that have not returned.
    abandoned: usize,
    settle: Duration,
    grace: Duration,
    /// The error codes already logged.
    logged: Vec<u32>,
}

impl DirectSpeaker {
    /// The direct speaker if the controller client could be loaded, else
    /// the fallback alone.
    pub fn choose(
        nvda: Result<Arc<dyn Controller>, String>,
        fallback: Box<dyn Speaker>,
        link: Link,
        log: Log,
    ) -> Box<dyn Speaker> {
        match nvda {
            Ok(nvda) => {
                log.info("speech: NVDA's controller client is called directly");
                Box::new(DirectSpeaker::new(nvda, fallback, link, log))
            }
            Err(e) => {
                log.warning(format!("speech: through Tolk only: {e}"));
                fallback
            }
        }
    }

    fn new(
        nvda: Arc<dyn Controller>,
        fallback: Box<dyn Speaker>,
        link: Link,
        log: Log,
    ) -> DirectSpeaker {
        DirectSpeaker {
            nvda,
            fallback,
            link,
            log,
            direct: true,
            calling: None,
            next: None,
            untracked: false,
            cancels_first: false,
            ended_early: None,
            unconfirmed: None,
            abandoned: 0,
            settle: SETTLE,
            grace: GRACE,
            logged: Vec::new(),
        }
    }

    /// Cancels what the game is saying: the call that waits, or else the
    /// words no call waits for, which the fallback may be saying through
    /// another screen reader. With neither, NVDA has nothing of the game's to
    /// cancel, and nothing is sent.
    fn cancel(&mut self) {
        if let Some(call) = &mut self.calling {
            let now = Instant::now();
            call.cancel.get_or_insert(Cancel {
                since: now,
                due: now.max(call.made + self.settle),
            });
        } else if std::mem::take(&mut self.untracked) {
            self.fallback.stop();
            self.send_cancel();
        }
    }

    fn send_cancel(&mut self) {
        if self.nvda.cancel_speech() == ERROR_SUCCESS {
            self.unconfirmed = Some(Instant::now());
        }
    }

    /// How long the next call still waits for the last cancel, which cannot
    /// end it in older NVDA.
    fn settling(&self) -> Option<Duration> {
        if self.cancels_first {
            return None;
        }
        self.settle
            .checked_sub(self.unconfirmed?.elapsed())
            .filter(|left| !left.is_zero())
    }

    fn fall_back(&mut self, id: u64, text: &str) {
        self.untracked = true;
        self.fallback.speak(id, text);
    }

    /// Says the next utterance, if any and if the last cancel is over; the
    /// previous call has returned.
    fn start_next(&mut self) {
        if self.direct && self.settling().is_some() {
            return;
        }
        let Some((id, text)) = self.next.take() else {
            return;
        };
        if !self.direct {
            return self.fall_back(id, &text);
        }
        let Some(ssml) = ssml(&text) else {
            let _ = self.link.reports.send((id, Some(SpeechEnd::Finished)));
            return;
        };
        if self.cancels_first {
            self.nvda.cancel_speech();
        }
        let nvda = self.nvda.clone();
        let commands = self.link.commands.clone();
        let spawned = std::thread::Builder::new()
            .name("speech call".to_owned())
            .spawn(move || {
                let code = nvda.speak_ssml(&ssml);
                let _ = commands.send(Command::Returned(id, code));
            });
        match spawned {
            Ok(_) => {
                self.calling = Some(Call {
                    id,
                    text,
                    made: Instant::now(),
                    cancel: None,
                })
            }
            Err(_) => self.fall_back(id, &text),
        }
    }

    /// The call may never return; its thread is left waiting.
    fn give_up_call(&mut self) {
        self.calling = None;
        self.cancels_first = true;
        self.abandoned += 1;
        self.log.warning(format!(
            "speech: NVDA did not end a cancelled utterance within {} s",
            self.grace.as_secs_f64()
        ));
        if self.abandoned >= MAX_ABANDONED {
            self.direct = false;
            self.log
                .warning("speech: NVDA is no longer called directly; speaking through Tolk");
        }
    }

    fn log_once(&mut self, code: u32, message: String) {
        if !self.logged.contains(&code) {
            self.logged.push(code);
            self.log.warning(message);
        }
    }
}

impl Speaker for DirectSpeaker {
    fn speak(&mut self, id: u64, text: &str) {
        if !self.direct {
            return self.fallback.speak(id, text);
        }
        // A key cancels a call too, but then the game answers the key.
        if let Some(ended) = self.ended_early.take()
            && ended.elapsed() > self.settle
        {
            self.cancels_first = false;
        }
        self.next = Some((id, text.to_owned()));
        self.cancel();
        if self.calling.is_none() {
            self.start_next();
        }
    }

    fn stop(&mut self) {
        if !self.direct {
            return self.fallback.stop();
        }
        self.next = None;
        self.cancel();
    }

    fn returned(&mut self, id: u64, code: u32) {
        let call = match self.calling.take() {
            Some(call) if call.id == id => call,
            // A call given up on has come back.
            other => {
                self.calling = other;
                self.abandoned = self.abandoned.saturating_sub(1);
                return;
            }
        };
        let end = match code {
            ERROR_SUCCESS => Some(SpeechEnd::Finished),
            // Too early for a cancel of the game's. The key that the game
            // answers may have cancelled what was said before it, with NVDA
            // about to say the answer.
            ERROR_CANCELLED if call.made.elapsed() < self.settle => {
                let _ = self.link.reports.send((id, Some(SpeechEnd::Unsure)));
                self.untracked = true;
                if call.cancel.is_some() {
                    self.cancel();
                } else {
                    self.ended_early = Some(Instant::now());
                }
                return self.start_next();
            }
            ERROR_CANCELLED => {
                self.unconfirmed = None;
                Some(SpeechEnd::Cancelled)
            }
            RPC_S_UNKNOWN_IF => {
                self.direct = false;
                self.log_once(
                    code,
                    "speech: NVDA is older than 2024.1 and cannot say when speech ends; \
                     speaking through Tolk"
                        .to_owned(),
                );
                None
            }
            _ => {
                self.log_once(
                    code,
                    format!("speech: NVDA's speakSsml failed with error {code}; using Tolk"),
                );
                None
            }
        };
        match end {
            Some(end) => {
                let _ = self.link.reports.send((id, Some(end)));
            }
            // Not said: the fallback says it, unless it was replaced or
            // stopped meanwhile.
            None if call.cancel.is_none() => self.fall_back(id, &call.text),
            None => {}
        }
        self.start_next();
    }

    fn tick(&mut self) {
        if let Some(call) = &mut self.calling {
            let Some(cancel) = &mut call.cancel else {
                return;
            };
            if cancel.since.elapsed() < self.grace {
                cancel.due = (Instant::now() + RETRY).min(cancel.since + self.grace);
                return self.send_cancel();
            }
            self.give_up_call();
        }
        self.start_next();
    }

    fn wait(&self) -> Option<Duration> {
        match &self.calling {
            Some(call) => {
                let cancel = call.cancel.as_ref()?;
                Some(cancel.due.saturating_duration_since(Instant::now()))
            }
            None => {
                self.next.as_ref()?;
                Some(self.settling().unwrap_or_default())
            }
        }
    }
}

#[cfg(windows)]
pub use dll::NvdaDll;

/// The controller client DLL, loaded at run time. All the unsafe code of
/// the direct route is here.
#[cfg(windows)]
mod dll {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    use super::Controller;

    /// `error_status_t __stdcall nvdaController_speakSsml(const wchar_t*
    /// ssml, SYMBOL_LEVEL, SPEECH_PRIORITY, boolean asynchronous)`. Both
    /// enums are `v1_enum` (32 bits); `boolean` is an unsigned char.
    type SpeakSsml = unsafe extern "system" fn(*const u16, i32, i32, u8) -> u32;
    /// `error_status_t __stdcall nvdaController_cancelSpeech(void)`.
    type CancelSpeech = unsafe extern "system" fn() -> u32;

    const SYMBOL_LEVEL_UNCHANGED: i32 = -1;
    const SPEECH_PRIORITY_NORMAL: i32 = 0;

    /// NVDA's controller client. The DLL is never unloaded: a call may
    /// still be waiting inside it when the game ends.
    pub struct NvdaDll {
        speak_ssml: SpeakSsml,
        cancel_speech: CancelSpeech,
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    impl NvdaDll {
        /// Loads the DLL at `path` and finds its two functions. Fails if
        /// either is missing, as in clients older than NVDA 2024.1.
        pub fn load(path: &Path) -> Result<NvdaDll, String> {
            if !path.is_file() {
                return Err(format!("{} is missing", path.display()));
            }
            let name = wide(path.as_os_str());
            // SAFETY: `name` is a nul-terminated wide path that outlives
            // the call. Loading runs the DLL's DllMain, which only makes
            // RPC binding handles (nvdaHelper/client/client.cpp).
            let module = unsafe { LoadLibraryW(name.as_ptr()) };
            if module == 0 {
                // SAFETY: reads the calling thread's last error; no
                // arguments.
                let code = unsafe { GetLastError() };
                return Err(format!("cannot load {}: error {code}", path.display()));
            }
            let find = |symbol: &[u8]| {
                // SAFETY: `module` is loaded and never freed; `symbol` is
                // a nul-terminated ASCII name.
                unsafe { GetProcAddress(module, symbol.as_ptr()) }.ok_or_else(|| {
                    let name = String::from_utf8_lossy(&symbol[..symbol.len() - 1]);
                    format!(
                        "{} has no {name}: it is older than NVDA 2024.1",
                        path.display()
                    )
                })
            };
            let speak = find(b"nvdaController_speakSsml\0")?;
            let cancel = find(b"nvdaController_cancelSpeech\0")?;
            // SAFETY: the exports have the signatures of `SpeakSsml` and
            // `CancelSpeech` (nvdaController.h of the client 2.0 and
            // later), and the module stays loaded for the process's life.
            let (speak_ssml, cancel_speech) = unsafe {
                (
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, SpeakSsml>(speak),
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, CancelSpeech>(
                        cancel,
                    ),
                )
            };
            Ok(NvdaDll {
                speak_ssml,
                cancel_speech,
            })
        }
    }

    impl Controller for NvdaDll {
        fn speak_ssml(&self, ssml: &str) -> u32 {
            let text: Vec<u16> = ssml.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `text` is nul-terminated and outlives the call, which
            // only reads it. The RPC stub may be called from any thread.
            unsafe {
                (self.speak_ssml)(
                    text.as_ptr(),
                    SYMBOL_LEVEL_UNCHANGED,
                    SPEECH_PRIORITY_NORMAL,
                    0,
                )
            }
        }

        fn cancel_speech(&self) -> u32 {
            // SAFETY: no arguments; the RPC stub may be called from any
            // thread, also while another thread waits in `speak_ssml`.
            unsafe { (self.cancel_speech)() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tts::{Progress, SpeechBackend, SpeechThread};
    use std::collections::VecDeque;
    use std::sync::{Condvar, Mutex};

    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        done()
    }

    /// When NVDA starts to listen for cancels on behalf of a call.
    #[derive(Clone, Copy, Debug)]
    enum Listens {
        /// NVDA 2026.1 and earlier.
        AsItsWordsBegin,
        /// NVDA 2026.2 and later.
        AsTheCallArrives,
    }
    use Listens::{AsItsWordsBegin, AsTheCallArrives};

    /// What NVDA's main thread has been asked to do.
    enum Job {
        Cancel,
        Speak(usize),
    }

    struct FakeState {
        listens: Listens,
        /// What every request is answered with at once, undone.
        refuses: Option<u32>,
        /// Calls do not get through until this is cleared.
        calls_held: bool,
        /// A call has been held.
        call_waits: bool,
        /// The requests that reached NVDA, in order.
        asked: Vec<String>,
        queue: VecDeque<Job>,
        /// Each call's words and its result, once it has one.
        calls: Vec<(String, Option<u32>)>,
        listening: Vec<usize>,
        /// The calls whose words NVDA has yet to finish, the first being said.
        speech: VecDeque<usize>,
        /// Nothing was said since the last cancel, which makes another do
        /// nothing (`_speechState.beenCanceled`).
        been_cancelled: bool,
        /// What NVDA said, and whether it was to the end.
        said: Vec<(String, bool)>,
    }

    /// NVDA as its source has it (`nvdaController_speakSsml` in
    /// `NVDAHelper/__init__.py`, `cancelSpeech` in `speech/speech.py`): a
    /// request waits in the queue of its main thread, which the test runs.
    struct FakeNvda {
        state: Mutex<FakeState>,
        changed: Condvar,
    }

    impl FakeNvda {
        fn new(listens: Listens) -> Arc<FakeNvda> {
            Arc::new(FakeNvda {
                state: Mutex::new(FakeState {
                    listens,
                    refuses: None,
                    calls_held: false,
                    call_waits: false,
                    asked: Vec::new(),
                    queue: VecDeque::new(),
                    calls: Vec::new(),
                    listening: Vec::new(),
                    speech: VecDeque::new(),
                    been_cancelled: true,
                    said: Vec::new(),
                }),
                changed: Condvar::new(),
            })
        }

        fn refusing(code: u32) -> Arc<FakeNvda> {
            let nvda = FakeNvda::new(AsTheCallArrives);
            nvda.refuse(Some(code));
            nvda
        }

        fn refuse(&self, code: Option<u32>) {
            self.state.lock().unwrap().refuses = code;
        }

        fn hold_calls(&self, hold: bool) {
            self.state.lock().unwrap().calls_held = hold;
            self.changed.notify_all();
        }

        /// NVDA's main thread does what waits in its queue.
        fn run_queue(&self) {
            let s = &mut *self.state.lock().unwrap();
            while let Some(job) = s.queue.pop_front() {
                match job {
                    Job::Speak(call) => {
                        s.been_cancelled = false;
                        s.speech.push_back(call);
                        if s.speech.len() == 1 {
                            s.begin();
                        }
                    }
                    Job::Cancel if s.been_cancelled => {}
                    Job::Cancel => {
                        s.been_cancelled = true;
                        if let Some(call) = s.speech.front() {
                            s.said.push((s.calls[*call].0.clone(), false));
                        }
                        s.speech.clear();
                        for call in std::mem::take(&mut s.listening) {
                            s.calls[call].1.get_or_insert(ERROR_CANCELLED);
                        }
                    }
                }
            }
            self.changed.notify_all();
        }

        /// The words being said come to their end.
        fn finish(&self) {
            let s = &mut *self.state.lock().unwrap();
            let call = s.speech.pop_front().expect("NVDA is saying something");
            s.said.push((s.calls[call].0.clone(), true));
            s.listening.retain(|&c| c != call);
            s.calls[call].1.get_or_insert(ERROR_SUCCESS);
            s.begin();
            self.changed.notify_all();
        }

        /// NVDA says something by itself.
        fn says(&self, words: &str) {
            {
                let s = &mut *self.state.lock().unwrap();
                s.queue.push_back(Job::Speak(s.calls.len()));
                s.calls.push((words.to_owned(), None));
            }
            self.run_queue();
        }

        /// The player presses a key, and NVDA has yet to act on it.
        fn key_pressed(&self) {
            self.state.lock().unwrap().queue.push_back(Job::Cancel);
        }

        /// The player presses Control.
        fn silenced_by_the_player(&self) {
            self.key_pressed();
            self.run_queue();
        }

        fn asked(&self) -> Vec<String> {
            self.state.lock().unwrap().asked.clone()
        }

        fn said(&self) -> Vec<(String, bool)> {
            self.state.lock().unwrap().said.clone()
        }
    }

    impl FakeState {
        fn begin(&mut self) {
            if let (AsItsWordsBegin, Some(&call)) = (self.listens, self.speech.front()) {
                self.listening.push(call);
            }
        }
    }

    impl Controller for FakeNvda {
        fn speak_ssml(&self, ssml: &str) -> u32 {
            let mut s = self.state.lock().unwrap();
            while s.calls_held {
                s.call_waits = true;
                s = self.changed.wait(s).unwrap();
            }
            let words = ssml.replace("<speak>", "").replace("</speak>", "");
            s.asked.push(words.clone());
            if let Some(code) = s.refuses {
                return code;
            }
            let call = s.calls.len();
            s.calls.push((words, None));
            if let AsTheCallArrives = s.listens {
                s.listening.push(call);
            }
            s.queue.push_back(Job::Speak(call));
            loop {
                if let Some(code) = s.calls[call].1 {
                    return code;
                }
                s = self.changed.wait(s).unwrap();
            }
        }

        fn cancel_speech(&self) -> u32 {
            let mut s = self.state.lock().unwrap();
            if let Some(code) = s.refuses {
                return code;
            }
            s.asked.push("(cancel)".to_owned());
            s.queue.push_back(Job::Cancel);
            ERROR_SUCCESS
        }
    }

    /// The fallback: records what it is asked, and cannot tell when speech
    /// ends.
    struct FakeTolk {
        asked: Arc<Mutex<Vec<String>>>,
        reports: std::sync::mpsc::Sender<crate::tts::Report>,
    }

    impl Speaker for FakeTolk {
        fn speak(&mut self, id: u64, text: &str) {
            self.asked.lock().unwrap().push(text.to_owned());
            let _ = self.reports.send((id, None));
        }

        fn stop(&mut self) {
            self.asked.lock().unwrap().push("(stop)".to_owned());
        }
    }

    struct Setup {
        speech: SpeechThread,
        nvda: Arc<FakeNvda>,
        tolk: Arc<Mutex<Vec<String>>>,
    }

    /// `settle` and `grace` as in [`DirectSpeaker`].
    fn setup(nvda: Arc<FakeNvda>, settle: Duration, grace: Duration) -> Setup {
        let tolk = Arc::new(Mutex::new(Vec::new()));
        let (n, t) = (nvda.clone(), tolk.clone());
        let speech = SpeechThread::spawn(true, move |link| {
            let fallback = Box::new(FakeTolk {
                asked: t,
                reports: link.reports.clone(),
            });
            let mut direct = DirectSpeaker::new(n, fallback, link, Log::silent());
            direct.settle = settle;
            direct.grace = grace;
            Box::new(direct)
        });
        Setup { speech, nvda, tolk }
    }

    impl Setup {
        /// Says `text` as the voice does, a stop first.
        fn say(&mut self, text: &str) {
            self.speech.stop().unwrap();
            self.speech.speak(text).unwrap();
        }

        /// Waits until NVDA has been asked this, in this order.
        fn nvda_is_asked(&self, expected: &[&str]) {
            assert!(
                eventually(|| self.nvda.asked() == expected),
                "NVDA was asked {:?}, not {expected:?}",
                self.nvda.asked()
            );
        }

        fn tolk_is_asked(&self, expected: &[&str]) {
            assert!(
                eventually(|| *self.tolk.lock().unwrap() == expected),
                "Tolk was asked {:?}, not {expected:?}",
                self.tolk.lock().unwrap()
            );
        }

        fn ends(&self, end: SpeechEnd) {
            assert!(eventually(|| self.speech.progress() == Progress::Ended(end)));
        }
    }

    /// Long enough that the test acts well within it.
    const SLOWLY: Duration = Duration::from_millis(400);
    /// No call is given up.
    const NEVER: Duration = Duration::from_secs(60);

    #[test]
    fn text_is_escaped_into_ssml() {
        assert_eq!(
            ssml(r#"a < b & "c" 'd' > e"#).unwrap(),
            "<speak>a &lt; b &amp; &quot;c&quot; &apos;d&apos; &gt; e</speak>"
        );
        assert_eq!(ssml("x\u{1}y\u{ffff}").unwrap(), "<speak>x y </speak>");
        assert_eq!(ssml("é\n2"), Some("<speak>é\n2</speak>".to_owned()));
        assert_eq!(ssml(""), None);
        assert_eq!(ssml(" \u{2}"), None);
    }

    #[test]
    fn each_message_is_said_once_and_to_its_end() {
        for listens in [AsItsWordsBegin, AsTheCallArrives] {
            let mut s = setup(FakeNvda::new(listens), SETTLE, GRACE);
            let lines = ["Nicely done!", "Victory!", "3 units produced"];
            for line in lines {
                s.say(line);
                assert!(eventually(|| s.nvda.asked().contains(&line.to_owned())));
                s.nvda.run_queue();
                assert_eq!(s.speech.progress(), Progress::Speaking, "{listens:?}");
                s.nvda.finish();
                s.ends(SpeechEnd::Finished);
            }
            let said = lines.map(|line| (line.to_owned(), true));
            assert_eq!(s.nvda.said(), said, "{listens:?}");
            s.tolk_is_asked(&[]);
        }
    }

    #[test]
    fn a_new_message_cuts_the_one_being_said_and_only_the_player_cancels_the_new_one() {
        for listens in [AsItsWordsBegin, AsTheCallArrives] {
            let mut s = setup(FakeNvda::new(listens), Duration::ZERO, GRACE);
            s.say("a");
            s.nvda_is_asked(&["a"]);
            s.nvda.run_queue();
            s.say("b");
            s.nvda_is_asked(&["a", "(cancel)"]);
            s.nvda.run_queue();
            s.nvda_is_asked(&["a", "(cancel)", "b"]);
            s.nvda.run_queue();
            assert_eq!(s.speech.progress(), Progress::Speaking, "{listens:?}");
            s.nvda.silenced_by_the_player();
            s.ends(SpeechEnd::Cancelled);
            assert_eq!(
                s.nvda.said(),
                [("a".to_owned(), false), ("b".to_owned(), false)]
            );
        }
    }

    #[test]
    fn the_cancel_of_a_message_that_ends_meanwhile_does_not_reach_the_next() {
        let mut s = setup(FakeNvda::new(AsTheCallArrives), SLOWLY, NEVER);
        s.say("a");
        s.nvda_is_asked(&["a"]);
        s.nvda.run_queue();
        s.speech.stop().unwrap();
        s.nvda_is_asked(&["a", "(cancel)"]);
        // "a" ends while the cancel still waits in NVDA's queue.
        s.nvda.finish();
        s.say("b");
        std::thread::sleep(Duration::from_millis(50));
        s.nvda_is_asked(&["a", "(cancel)"]);
        s.nvda.run_queue();
        s.nvda_is_asked(&["a", "(cancel)", "b"]);
        s.nvda.run_queue();
        s.nvda.finish();
        s.ends(SpeechEnd::Finished);
        assert_eq!(
            s.nvda.said(),
            [("a".to_owned(), true), ("b".to_owned(), true)]
        );
    }

    #[test]
    fn a_message_replaced_at_once_is_cancelled_after_it_reaches_nvda() {
        let nvda = FakeNvda::new(AsTheCallArrives);
        nvda.hold_calls(true);
        let mut s = setup(nvda, SLOWLY, NEVER);
        s.say("a");
        assert!(eventually(|| s.nvda.state.lock().unwrap().call_waits));
        s.say("b");
        std::thread::sleep(Duration::from_millis(20));
        s.nvda_is_asked(&[]);
        s.nvda.hold_calls(false);
        s.nvda_is_asked(&["a", "(cancel)"]);
        s.nvda.run_queue();
        s.nvda_is_asked(&["a", "(cancel)", "b"]);
    }

    #[test]
    fn a_message_whose_own_key_ends_its_call_can_still_be_cut() {
        let mut s = setup(FakeNvda::new(AsTheCallArrives), SLOWLY, NEVER);
        s.nvda.says("notification");
        s.nvda.key_pressed();
        s.say("a");
        s.nvda_is_asked(&["a"]);
        s.nvda.run_queue();
        // NVDA says "a", and nothing will tell when it ends.
        s.ends(SpeechEnd::Unsure);
        s.say("b");
        s.nvda_is_asked(&["a", "(cancel)"]);
        s.nvda.run_queue();
        s.nvda_is_asked(&["a", "(cancel)", "b"]);
        assert_eq!(
            s.nvda.said(),
            [("notification".to_owned(), false), ("a".to_owned(), false)]
        );
    }

    #[test]
    fn a_message_replaced_before_its_own_key_ends_its_call_is_cut() {
        let mut s = setup(FakeNvda::new(AsTheCallArrives), SLOWLY, NEVER);
        s.nvda.says("notification");
        s.nvda.key_pressed();
        s.say("a");
        s.nvda_is_asked(&["a"]);
        s.say("b");
        std::thread::sleep(Duration::from_millis(20));
        s.nvda.run_queue();
        s.nvda_is_asked(&["a", "(cancel)"]);
        s.nvda.run_queue();
        s.nvda_is_asked(&["a", "(cancel)", "b"]);
    }

    #[test]
    fn a_stop_just_before_the_game_closes_is_sent_in_time_and_before_it_has_closed() {
        let mut s = setup(FakeNvda::new(AsTheCallArrives), SETTLE, NEVER);
        let start = Instant::now();
        s.say("a");
        s.nvda_is_asked(&["a"]);
        s.speech.stop().unwrap();
        let Setup { speech, nvda, .. } = s;
        drop(speech);
        assert_eq!(nvda.asked(), ["a", "(cancel)"]);
        // Not so early that it could overtake the message.
        assert!(start.elapsed() >= SETTLE);
    }

    #[test]
    fn a_stop_carried_out_while_the_game_closes_is_not_sent_again() {
        let mut s = setup(FakeNvda::new(AsTheCallArrives), Duration::ZERO, NEVER);
        s.say("a");
        s.nvda_is_asked(&["a"]);
        s.nvda.run_queue();
        s.speech.stop().unwrap();
        s.nvda_is_asked(&["a", "(cancel)"]);
        let Setup { speech, nvda, .. } = s;
        let main_thread = {
            let nvda = nvda.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(10));
                nvda.run_queue();
            })
        };
        drop(speech);
        main_thread.join().unwrap();
        // Another would cut what NVDA says next.
        assert_eq!(nvda.asked(), ["a", "(cancel)"]);
    }

    #[test]
    fn once_older_nvda_loses_a_call_the_game_cuts_what_nvda_says_by_itself() {
        let mut s = setup(FakeNvda::new(AsItsWordsBegin), Duration::ZERO, GRACE);
        s.nvda.says("s");
        s.say("lost");
        s.nvda_is_asked(&["lost"]);
        // A key silences it before its words begin.
        s.nvda.silenced_by_the_player();
        s.say("answer");
        s.nvda_is_asked(&["lost", "(cancel)"]);
        for answer in ["answer", "next"] {
            assert!(eventually(|| s.nvda.asked().contains(&answer.to_owned())));
            s.nvda.run_queue();
            s.nvda.finish();
            s.ends(SpeechEnd::Finished);
            if answer == "answer" {
                s.nvda.says("f");
                s.say("next");
            }
        }
        assert_eq!(
            s.nvda.said(),
            [
                ("s".to_owned(), false),
                ("answer".to_owned(), true),
                ("f".to_owned(), false),
                ("next".to_owned(), true)
            ]
        );
    }

    #[test]
    fn a_call_ended_early_shows_newer_nvda_unless_the_next_message_follows_at_once() {
        let grace = Duration::from_millis(20);
        let mut s = setup(FakeNvda::new(AsTheCallArrives), SLOWLY, grace);
        // NVDA stalls, and the call is given up as if older NVDA had lost it.
        s.say("stalled");
        s.nvda_is_asked(&["stalled"]);
        s.say("a");
        s.nvda_is_asked(&["stalled", "(cancel)", "a"]);
        s.nvda.run_queue();
        s.ends(SpeechEnd::Unsure);
        // As the answer to a key held down.
        s.say("b");
        // One cancel for "a", and one before "b", still as for older NVDA.
        s.nvda_is_asked(&["stalled", "(cancel)", "a", "(cancel)", "(cancel)", "b"]);
        s.nvda.run_queue();
        s.ends(SpeechEnd::Unsure);
        std::thread::sleep(SLOWLY);
        // The stop comes a moment before "c", which waits for it.
        s.speech.stop().unwrap();
        assert!(eventually(|| s
            .nvda
            .asked()
            .ends_with(&["(cancel)".to_owned()])));
        s.speech.speak("c").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(!s.nvda.asked().contains(&"c".to_owned()));
        s.nvda.run_queue();
        assert!(eventually(|| s.nvda.asked().contains(&"c".to_owned())));
        // Each cancel cut a message: none goes before "d".
        s.nvda.run_queue();
        s.nvda.finish();
        s.ends(SpeechEnd::Finished);
        s.say("d");
        assert!(eventually(|| s.nvda.asked().contains(&"d".to_owned())));
        assert!(s.nvda.asked().ends_with(&["c".to_owned(), "d".to_owned()]));
    }

    #[test]
    fn with_32_calls_that_never_return_tolk_says_the_rest() {
        // NVDA with speech off: calls neither end nor cancel.
        let grace = Duration::from_millis(20);
        let mut s = setup(FakeNvda::new(AsTheCallArrives), Duration::ZERO, grace);
        for n in 1..=32 {
            let text = n.to_string();
            s.say(&text);
            assert!(eventually(|| s.nvda.asked().contains(&text)));
        }
        s.say("the rest");
        s.tolk_is_asked(&["the rest"]);
        assert!(eventually(|| s.speech.progress() == Progress::Unknown));
        s.speech.stop().unwrap();
        s.tolk_is_asked(&["the rest", "(stop)"]);
    }

    #[test]
    fn an_old_nvda_answering_1717_falls_back_to_tolk_for_good() {
        let mut s = setup(FakeNvda::refusing(RPC_S_UNKNOWN_IF), SETTLE, GRACE);
        s.speech.speak("a").unwrap();
        s.tolk_is_asked(&["a"]);
        assert!(eventually(|| s.speech.progress() == Progress::Unknown));
        s.speech.speak("b").unwrap();
        s.tolk_is_asked(&["a", "b"]);
        s.nvda_is_asked(&["a"]);
        // The end of "b" is left to the estimate.
        assert!(eventually(|| s.speech.progress() == Progress::Unknown));
    }

    #[test]
    fn what_tolk_said_is_stopped_before_nvda_says_the_next() {
        // RPC_S_SERVER_UNAVAILABLE: NVDA is not running.
        let mut s = setup(FakeNvda::refusing(1722), SLOWLY, NEVER);
        s.speech.speak("a").unwrap();
        s.tolk_is_asked(&["a"]);
        s.speech.speak("b").unwrap();
        s.tolk_is_asked(&["a", "(stop)", "b"]);
        s.nvda_is_asked(&["a", "b"]);
        // NVDA starts, and Tolk's speech may be in its queue.
        s.nvda.refuse(None);
        s.speech.speak("c").unwrap();
        s.tolk_is_asked(&["a", "(stop)", "b", "(stop)"]);
        s.nvda_is_asked(&["a", "b", "(cancel)"]);
        s.nvda.run_queue();
        s.nvda_is_asked(&["a", "b", "(cancel)", "c"]);
        s.nvda.run_queue();
        s.nvda.finish();
        s.ends(SpeechEnd::Finished);
    }

    #[test]
    fn a_client_without_speak_ssml_falls_back_to_tolk() {
        let tolk = Arc::new(Mutex::new(Vec::new()));
        let asked = tolk.clone();
        let mut speech = SpeechThread::spawn(true, move |link| {
            let reports = link.reports.clone();
            let missing = Err("no nvdaController_speakSsml".to_owned());
            let fallback = Box::new(FakeTolk { asked, reports });
            DirectSpeaker::choose(missing, fallback, link, Log::silent())
        });
        speech.speak("a").unwrap();
        assert!(eventually(|| *tolk.lock().unwrap() == ["a"]));
        assert!(eventually(|| speech.progress() == Progress::Unknown));
    }

    #[test]
    fn nothing_to_say_is_over_at_once() {
        let mut s = setup(FakeNvda::new(AsTheCallArrives), SETTLE, GRACE);
        s.say("");
        s.ends(SpeechEnd::Finished);
        s.nvda_is_asked(&[]);
        s.tolk_is_asked(&[]);
    }
}
