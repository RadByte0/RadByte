//! Async TCP stream wrapper with optional `AES-128-CFB8` Minecraft encryption.

use std::hash::Hasher;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use rustc_hash::FxHasher;

use rad_core::crypto::MinecraftCipher;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

/// Wraps a [`TcpStream`] with an optional [`MinecraftCipher`] so `copy_bidirectional`
/// and framed packet I/O work seamlessly before and after encryption is enabled.
pub struct EncryptedStream<S = TcpStream> {
    inner: S,
    cipher: Option<MinecraftCipher>,
    /// Encrypted bytes not yet accepted by the socket. Retained across
    /// partial writes/Pending so retries never re-copy or re-encrypt
    /// (the previous implementation restored a cloned cipher and
    /// re-encrypted the whole buffer on every retry).
    pending: Vec<u8>,
    pending_off: usize,
    /// Plaintext length + hash of the pending batch, identifying a
    /// legitimate retry of the same call vs. a new buffer presented
    /// after a cancelled write (which must be encrypted, not swallowed).
    pending_total: usize,
    pending_hash: u64,
}

fn plaintext_hash<'a>(slices: impl Iterator<Item = &'a [u8]>) -> u64 {
    // FxHasher with its fixed seed is deterministic across calls (unlike
    // `DefaultHasher`, which is randomly keyed per instance and must NOT
    // be used for retry matching). `FxHasher::write` hashes each call
    // independently, so feed it fixed-size chunks: the result then depends
    // only on the concatenated content, not on how the caller sliced it
    // (`poll_write` vs `poll_write_vectored` retries must still match).
    let mut hasher = FxHasher::default();
    let mut stage = [0u8; 64];
    let mut staged = 0usize;
    for slice in slices {
        let mut rest = slice;
        while !rest.is_empty() {
            let n = rest.len().min(stage.len() - staged);
            stage[staged..staged + n].copy_from_slice(&rest[..n]);
            staged += n;
            rest = &rest[n..];
            if staged == stage.len() {
                hasher.write(&stage);
                staged = 0;
            }
        }
    }
    if staged > 0 {
        hasher.write(&stage[..staged]);
    }
    hasher.finish()
}

impl<S> EncryptedStream<S> {
    /// Creates a new unencrypted [`EncryptedStream`] over `inner`.
    #[must_use]
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            cipher: None,
            pending: Vec::new(),
            pending_off: 0,
            pending_total: 0,
            pending_hash: 0,
        }
    }

    /// Enables `AES-128-CFB8` encryption and decryption for all subsequent I/O.
    pub fn enable_encryption(&mut self, shared_secret: &[u8; 16]) {
        self.cipher = Some(MinecraftCipher::new(shared_secret));
    }

    /// Enables directional `AES-128-CFB8` (independent encryption and
    /// decryption keys/IVs) for all subsequent I/O, as used by the 26.4+
    /// X25519 login flow.
    pub fn enable_encryption_directional(
        &mut self,
        encrypt_key: &[u8; 16],
        encrypt_iv: &[u8; 16],
        decrypt_key: &[u8; 16],
        decrypt_iv: &[u8; 16],
    ) {
        self.cipher = Some(MinecraftCipher::new_directional(
            encrypt_key,
            encrypt_iv,
            decrypt_key,
            decrypt_iv,
        ));
    }

    /// Decrypts bytes that were already buffered when encryption was enabled
    /// mid-stream. After the peer's `EncryptionResponse`, everything it sent
    /// is ciphertext, including bytes read into a caller buffer before this
    /// side turned its cipher on. A no-op when encryption is disabled.
    pub fn decrypt_buffered(&mut self, data: &mut [u8]) {
        if let Some(cipher) = self.cipher.as_mut() {
            cipher.decrypt(data);
        }
    }

    /// Exports the current `AES-128-CFB8` cipher state, if encryption is enabled.
    #[must_use]
    pub fn cipher_state(&self) -> Option<rad_core::security::crypto::MinecraftCipherState> {
        self.cipher.as_ref().map(MinecraftCipher::snapshot)
    }

    /// Restores an [`EncryptedStream`] over `inner` and optional [`rad_core::security::crypto::MinecraftCipherState`].
    #[allow(dead_code)]
    #[must_use]
    pub fn from_cipher_state(
        inner: S,
        state: Option<rad_core::security::crypto::MinecraftCipherState>,
    ) -> Self {
        Self {
            inner,
            cipher: state.map(MinecraftCipher::from_snapshot),
            pending: Vec::new(),
            pending_off: 0,
            pending_total: 0,
            pending_hash: 0,
        }
    }

    /// Consumes the [`EncryptedStream`] and returns the underlying stream.
    #[must_use]
    pub fn into_inner(self) -> S {
        debug_assert!(
            self.pending_off >= self.pending.len(),
            "into_inner discards retained encrypted output; flush first"
        );
        self.inner
    }

    /// True when no encrypted output is retained unsent. Hot-upgrade
    /// export must flush first: cipher state has already advanced past
    /// retained bytes, so exporting them separately would corrupt CFB8.
    #[must_use]
    pub fn pending_is_empty(&self) -> bool {
        self.pending_off >= self.pending.len()
    }
}

impl<S: AsyncWrite + Unpin> EncryptedStream<S> {
    /// Drains retained encrypted bytes. The cipher has already advanced
    /// past all of them; the caller has not yet received an `Ok`, so
    /// this returns `Pending` until everything is on the socket and
    /// only then `Ok`, never a partial plaintext count (CFB8 encrypted
    /// streams cannot honor partial-accept + caller-resends-rest).
    fn poll_drain_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.pending_off < self.pending.len() {
            let remaining = &self.pending[self.pending_off..];
            match Pin::new(&mut self.inner).poll_write(cx, remaining) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write encrypted bytes to socket",
                    )));
                }
                Poll::Ready(Ok(n)) => {
                    self.pending_off += n;
                }
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
        self.pending.clear();
        self.pending_off = 0;
        self.pending_total = 0;
        self.pending_hash = 0;
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for EncryptedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let after = buf.filled().len();
            if after > before
                && let Some(cipher) = self.cipher.as_mut()
            {
                cipher.decrypt(&mut buf.filled_mut()[before..after]);
            }
        }
        poll
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for EncryptedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.cipher.is_none() {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        }
        let total = buf.len();
        if total == 0 {
            return Poll::Ready(Ok(0));
        }
        // Since partial accepts can't be reported (the caller would
        // re-present already-encrypted plaintext remainder), we hold
        // `Pending` until the whole buffer is on the socket, then
        // return `Ok(total)`. Pending at entry means an earlier call
        // hasn't been acknowledged yet; its encrypted bytes drain first.
        // A retry of that same call (same length + plaintext hash) is
        // reported `Ok(total)` without re-encrypting; a DIFFERENT buffer
        // (previous write abandoned via timeout-cancel) is then
        // encrypted and sent normally instead of being swallowed.
        if this.pending_off < this.pending.len() {
            // Retained batch identity, saved before draining: a completed
            // drain clears it. The plaintext hash of the caller's buffer
            // is only computed after the drain finishes (retry check), not
            // on entry, so a still-Pending drain costs no hashing.
            let pending_total = this.pending_total;
            let pending_hash = this.pending_hash;
            match this.poll_drain_pending(cx) {
                Poll::Ready(Ok(())) => {
                    if total == pending_total
                        && plaintext_hash(std::iter::once(buf)) == pending_hash
                    {
                        return Poll::Ready(Ok(total));
                    }
                }
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
        this.pending.clear();
        this.pending_off = 0;
        this.pending.extend_from_slice(buf);
        {
            let cipher = this.cipher.as_mut().expect("checked above");
            cipher.encrypt(&mut this.pending);
        }
        match this.poll_drain_pending(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(total)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => {
                // Only now is the identity needed: the next poll may retry
                // this same buffer, and it must be acked without resending.
                this.pending_total = total;
                this.pending_hash = plaintext_hash(std::iter::once(buf));
                Poll::Pending
            }
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        // Flush must first push any retained encrypted bytes.
        match this.poll_drain_pending(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
            Poll::Pending => return Poll::Pending,
        }
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        match this.poll_drain_pending(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
            Poll::Pending => return Poll::Pending,
        }
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.cipher.is_none() {
            return Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        }
        let total: usize = bufs.iter().map(|b| b.len()).sum();
        if total == 0 {
            return Poll::Ready(Ok(0));
        }
        // Pending at entry: earlier call not yet acknowledged; drain
        // its encrypted bytes first (caller re-presents nothing). The
        // retry hash is only computed once the drain completes, never on
        // entry (a still-Pending drain costs no hashing).
        if this.pending_off < this.pending.len() {
            let pending_total = this.pending_total;
            let pending_hash = this.pending_hash;
            match this.poll_drain_pending(cx) {
                Poll::Ready(Ok(())) => {
                    if total == pending_total
                        && plaintext_hash(bufs.iter().map(|b| &**b)) == pending_hash
                    {
                        return Poll::Ready(Ok(total));
                    }
                }
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
        // Flatten once and encrypt in a single pass into the pending
        // buffer (previously only the first slice was written per call,
        // and every retry re-copied/re-encrypted the whole batch).
        this.pending.clear();
        this.pending_off = 0;
        for buf in bufs {
            this.pending.extend_from_slice(buf);
        }
        {
            let cipher = this.cipher.as_mut().expect("checked above");
            cipher.encrypt(&mut this.pending);
        }
        match this.poll_drain_pending(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(total)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => {
                // Identity is only needed for a future retry of this batch.
                this.pending_total = total;
                this.pending_hash = plaintext_hash(bufs.iter().map(|b| &**b));
                Poll::Pending
            }
        }
    }

    fn is_write_vectored(&self) -> bool {
        // Encrypted vectored writes are supported (flatten + one encrypt
        // pass into the pending buffer).
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn plaintext_hash_is_slice_boundary_independent_and_deterministic() {
        let whole = plaintext_hash(std::iter::once(b"hello world, fxhash!".as_slice()));
        let split =
            plaintext_hash([b"hello ".as_slice(), b"", b"world, fxhash!".as_slice()].into_iter());
        let bytewise = plaintext_hash(b"hello world, fxhash!".iter().map(std::slice::from_ref));
        assert_eq!(whole, split);
        assert_eq!(whole, bytewise);
        // Deterministic across calls (retry matching relies on it) and
        // content-sensitive.
        assert_eq!(
            whole,
            plaintext_hash(std::iter::once(b"hello world, fxhash!".as_slice()))
        );
        assert_ne!(
            whole,
            plaintext_hash(std::iter::once(b"hello world, fxhash?".as_slice()))
        );
    }

    #[test]
    fn decrypt_buffered_decrypts_already_read_ciphertext() {
        let secret = [11u8; 16];
        let mut stream = EncryptedStream::new(());
        stream.enable_encryption(&secret);
        let plaintext = b"buffered-after-encryption-response";
        let mut ciphertext = plaintext.to_vec();
        MinecraftCipher::new(&secret).encrypt(&mut ciphertext);
        stream.decrypt_buffered(&mut ciphertext);
        assert_eq!(&ciphertext, plaintext);
    }

    #[test]
    fn decrypt_buffered_is_a_noop_before_encryption() {
        let mut stream = EncryptedStream::new(());
        let mut data = *b"still-plaintext";
        stream.decrypt_buffered(&mut data);
        assert_eq!(&data, b"still-plaintext");
    }

    #[tokio::test]
    async fn encrypted_vectored_write_sends_all_buffers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = EncryptedStream::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        let (mut reader, _) = listener.accept().await.unwrap();
        writer.enable_encryption(&[7u8; 16]);
        let written = writer
            .write_vectored(&[
                io::IoSlice::new(b"hello "),
                io::IoSlice::new(b""),
                io::IoSlice::new(b"world"),
            ])
            .await
            .unwrap();
        assert_eq!(written, 11);
        writer.flush().await.unwrap();
        let mut raw = [0u8; 11];
        reader.read_exact(&mut raw).await.unwrap();
        let mut cipher = MinecraftCipher::new(&[7u8; 16]);
        cipher.decrypt(&mut raw);
        assert_eq!(&raw, b"hello world");
    }

    /// Inner stream that alternates Pending / small partial accepts.
    struct PartialWriter {
        accepted: Vec<u8>,
        max_chunk: usize,
        allow: bool,
    }

    impl AsyncRead for PartialWriter {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for PartialWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if !self.allow {
                self.allow = true;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            self.allow = false;
            let n = self.max_chunk.min(buf.len());
            self.accepted.extend_from_slice(&buf[..n]);
            Poll::Ready(Ok(n))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn encrypted_write_all_survives_partial_writes_and_pending() {
        let mut enc = EncryptedStream::new(PartialWriter {
            accepted: Vec::new(),
            max_chunk: 7,
            allow: false,
        });
        enc.enable_encryption(&[3u8; 16]);
        let plaintext: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        enc.write_all(&plaintext).await.unwrap();
        let accepted = enc.into_inner().accepted;
        assert_eq!(accepted.len(), plaintext.len());
        let mut cipher = MinecraftCipher::new(&[3u8; 16]);
        let mut decoded = accepted.clone();
        cipher.decrypt(&mut decoded);
        assert_eq!(decoded, plaintext);
    }

    #[tokio::test]
    async fn abandoned_encrypted_write_then_new_buffer_both_delivered() {
        // Start a write, poll once manually (mock returns Pending,
        // leaving bytes retained in pending), drop the future, then
        // write a different buffer: pending bytes must be drained
        // exactly once before the replacement is encrypted.
        let mut enc2 = EncryptedStream::new(PartialWriter {
            accepted: Vec::new(),
            max_chunk: 4,
            allow: false,
        });
        enc2.enable_encryption(&[5u8; 16]);
        {
            let mut fut =
                std::future::poll_fn(|cx| Pin::new(&mut enc2).poll_write(cx, b"abandoned-data"));
            futures_poll_once(&mut fut);
        }
        enc2.write_all(b"replacement!").await.unwrap();
        let accepted = enc2.into_inner().accepted;
        let mut cipher = MinecraftCipher::new(&[5u8; 16]);
        let mut plain = accepted.clone();
        cipher.decrypt(&mut plain);
        assert_eq!(plain, b"abandoned-datareplacement!");
    }

    fn futures_poll_once<Fut: std::future::Future + Unpin>(fut: &mut Fut) {
        use std::task::Context;
        let waker = futures_test_waker();
        let mut cx = Context::from_waker(&waker);
        let _ = Pin::new(fut).poll(&mut cx);
    }

    fn futures_test_waker() -> std::task::Waker {
        std::task::Waker::noop().clone()
    }

    #[tokio::test]
    async fn encrypted_write_all_roundtrips() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut writer = EncryptedStream::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        let (mut reader, _) = listener.accept().await.unwrap();
        writer.enable_encryption(&[9u8; 16]);
        writer.write_all(b"first-packet").await.unwrap();
        writer.write_all(b"second").await.unwrap();
        writer.flush().await.unwrap();
        let mut raw = [0u8; 18];
        reader.read_exact(&mut raw).await.unwrap();
        let mut cipher = MinecraftCipher::new(&[9u8; 16]);
        cipher.decrypt(&mut raw);
        assert_eq!(&raw, b"first-packetsecond");
    }
}
