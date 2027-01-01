use async_trait::async_trait;
use audio_capture::AudioClip;
use recognizer::{RecognitionResult, Recognizer, RecognizerChain, RecognizerError};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Instant;

struct Miss(Arc<AtomicUsize>);
#[async_trait]
impl Recognizer for Miss {
    fn id(&self) -> &'static str {
        "miss"
    }
    async fn recognize(&self, _: &AudioClip) -> Result<Option<RecognitionResult>, RecognizerError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    }
}

#[tokio::test]
async fn a_miss_still_tries_other_sources() {
    let count = Arc::new(AtomicUsize::new(0));
    let chain = RecognizerChain {
        recognizers: vec![Arc::new(Miss(count.clone())), Arc::new(Miss(count.clone()))],
    };
    let clip = AudioClip {
        samples: vec![0.; 42400],
        start: Instant::now(),
        end: Instant::now(),
        device_id: String::new(),
        is_microphone: true,
    };
    assert!(chain.recognize(&clip).await.unwrap().is_none());
    assert_eq!(count.load(Ordering::Relaxed), 2);
}
