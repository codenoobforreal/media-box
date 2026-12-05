//! Ctrl+C 取消：区分「用户取消」与普通失败，支持二次强退。

use anyhow::Result;
use std::sync::Mutex;
#[cfg(feature = "app")]
use {anyhow::Context, std::io::IsTerminal, std::process, std::sync::Arc};

/// 取消标记：把「用户取消」与普通失败区分开。
///
/// 各阶段检测到取消后返回该错误，上层据此结束整批任务，而不是把它算作失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("用户取消了当前操作")]
pub struct Cancelled;

impl Cancelled {
    /// 判断任意错误（含 `anyhow` 的上下文链）是否由取消引起。
    pub fn is_in(error: &anyhow::Error) -> bool {
        error.chain().any(<dyn std::error::Error>::is::<Cancelled>)
    }
}

#[derive(Debug, Default)]
struct CancelState {
    cancelled: bool,
    second_press_armed: bool,
}

/// 取消状态句柄，可在信号线程与工作线程间共享。
#[derive(Debug, Default)]
pub struct Canceller {
    state: Mutex<CancelState>,
}

impl Canceller {
    /// 构造取消句柄（等价于 Default）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 由 ctrlc handler 调用。返回 true 表示调用方应立即 `process::exit(1)`
    ///
    /// 把"是否强退"的决策留给调用方，而不是在这里 exit
    pub fn on_ctrl_c(&self) -> bool {
        // 锁中毒时仍能取到内部数据：信号处理线程里 panic 的代价比带着过期状态继续更高。
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if state.second_press_armed {
            return true;
        }

        state.second_press_armed = true;
        state.cancelled = true;
        false
    }

    /// 直接置位取消标记，供非 Ctrl+C 路径使用。
    pub fn cancel(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancelled = true;
    }

    /// 是否已被取消。
    pub fn is_cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancelled
    }

    /// 已取消则返回 Cancelled，否则返回 Ok。
    ///
    /// # Errors
    ///
    /// 已取消时返回 [`Cancelled`]。
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }
}

/// 注册全局 Ctrl+C handler，返回共享的 Canceller
///
/// # Errors
///
/// 系统不允许安装信号处理器时返回错误。
#[cfg(feature = "app")]
pub fn install() -> Result<Arc<Canceller>> {
    let canceller = Arc::new(Canceller::new());
    let for_handler = Arc::clone(&canceller);

    ctrlc::set_handler(move || {
        if for_handler.on_ctrl_c() {
            // 强退不经渲染线程收尾：先清临时样本（SampleCache::drop 不会执行），
            // 再恢复被隐藏的光标，否则会留下半成品文件和隐藏的终端光标。
            crate::temp_files::cleanup();
            if std::io::stdout().is_terminal() {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Show);
            }
            process::exit(1);
        }
    })
    .context("设置 Ctrl-C 处理器失败")?;

    Ok(canceller)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_press_cancels_second_press_forces_exit() {
        let canceller = Canceller::new();
        assert!(!canceller.is_cancelled());

        assert!(!canceller.on_ctrl_c(), "第一次应走优雅取消");
        assert!(canceller.is_cancelled());

        assert!(canceller.on_ctrl_c(), "第二次应强退");
    }

    #[test]
    fn cancel_is_idempotent_and_check_reports_cancelled() {
        let canceller = Canceller::new();
        canceller.cancel();
        canceller.cancel();

        assert!(canceller.is_cancelled());
        assert!(matches!(canceller.check(), Err(Cancelled)));
    }

    #[test]
    fn cancelled_is_found_through_the_context_chain() {
        let error = anyhow::Error::new(Cancelled).context("样本编码失败");
        assert!(Cancelled::is_in(&error), "上下文包装后仍应识别取消");

        let ordinary = anyhow::anyhow!("普通失败");
        assert!(!Cancelled::is_in(&ordinary));
    }
}
