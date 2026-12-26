use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::agent::{AgentOutcome, AgentRequest, AgentRunner};
use crate::{Error, Result};
use async_trait::async_trait;

type Handler = Arc<
    dyn Fn(AgentRequest) -> Pin<Box<dyn Future<Output = Result<AgentOutcome>> + Send>>
        + Send
        + Sync,
>;

/// Answers from the scripted queue, then the handler, then the fallback. Clones share state.
#[derive(Clone, Default)]
pub struct FakeAgentRunner {
    script: Arc<Mutex<VecDeque<Result<AgentOutcome>>>>,
    requests: Arc<Mutex<Vec<AgentRequest>>>,
    handler: Option<Handler>,
    fallback: Option<AgentOutcome>,
}

impl FakeAgentRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scripted(outcomes: impl IntoIterator<Item = AgentOutcome>) -> Self {
        let r = Self::new();
        for o in outcomes {
            r.push(o);
        }
        r
    }

    pub fn with_fallback(mut self, outcome: AgentOutcome) -> Self {
        self.fallback = Some(outcome);
        self
    }

    pub fn with_handler<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(AgentRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<AgentOutcome>> + Send + 'static,
    {
        self.handler = Some(Arc::new(move |r| Box::pin(f(r))));
        self
    }

    pub fn push(&self, outcome: AgentOutcome) {
        self.script.lock().unwrap().push_back(Ok(outcome));
    }

    pub fn push_err(&self, error: Error) {
        self.script.lock().unwrap().push_back(Err(error));
    }

    pub fn requests(&self) -> Vec<AgentRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl AgentRunner for FakeAgentRunner {
    async fn run(&self, req: AgentRequest) -> Result<AgentOutcome> {
        self.requests.lock().unwrap().push(req.clone());
        let next = self.script.lock().unwrap().pop_front();
        match next {
            Some(r) => r,
            None => match (&self.handler, &self.fallback) {
                (Some(h), _) => h(req).await,
                (None, Some(o)) => Ok(o.clone()),
                (None, None) => Err(Error::Agent("no scripted outcome".into())),
            },
        }
    }
}
