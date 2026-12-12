//! Async TCP stream wrapper with optional `AES-128-CFB8` Minecraft encryption.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use rad_core::crypto::MinecraftCipher;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

/// Wraps a [`TcpStream`] with an optional [`MinecraftCipher`] so `copy_bidirectional`
/// and framed packet I/O work seamlessly before and after encryption is enabled.
pub struct EncryptedStream {
    inner: TcpStream,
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
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for slice in slices {
        hasher.write(slice);
    }
    hasher.finish()
}

impl EncryptedStream {
    /// Creates a new unencrypted [`EncryptedStream`].
    #[must_use]
    pub fn new(inner: TcpStream) -> Self {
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

    /// Exports the current `AES-128-CFB8` cipher state, if encryption is enabled.
    #[must_use]
    pub fn cipher_state(&self) -> Option<rad_core::security::crypto::MinecraftCipherState> {
        self.cipher.as_ref().map(MinecraftCipher::snapshot)
    }

    /// Restores an [`EncryptedStream`] from a [`TcpStream`] and optional [`MinecraftCipherState`].
    #[allow(dead_code)]
    #[must_use]
    pub fn from_cipher_state(
        inner: TcpStream,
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

    /// Consumes the [`EncryptedStream`] and returns the underlying [`TcpStream`].
    #[must_use]
    pub fn into_inner(self) -> TcpStream {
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

impl AsyncRead for EncryptedStream {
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

impl AsyncWrite for EncryptedStream {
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
            let is_retry = total == this.pending_total
                && plaintext_hash(std::iter::once(buf)) == this.pending_hash;
            match this.poll_drain_pending(cx) {
                Poll::Ready(Ok(())) => {
                    if is_retry {
                        return Poll::Ready(Ok(total));
                    }
                }
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
        this.pending.clear();
        this.pending_off = 0;
        this.pending_total = total;
        this.pending_hash = plaintext_hash(std::iter::once(buf));
        this.pending.extend_from_slice(buf);
        {
            let cipher = this.cipher.as_mut().expect("checked above");
            cipher.encrypt(&mut this.pending);
        }
        match this.poll_drain_pending(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(total)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => Poll::Pending,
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
        // its encrypted bytes first (caller re-presents nothing).
        if this.pending_off < this.pending.len() {
            let is_retry = total == this.pending_total
                && plaintext_hash(bufs.iter().map(|b| &**b)) == this.pending_hash;
            match this.poll_drain_pending(cx) {
                Poll::Ready(Ok(())) => {
                    if is_retry {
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
        this.pending_total = total;
        this.pending_hash = plaintext_hash(bufs.iter().map(|b| &**b));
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
            Poll::Pending => Poll::Pending,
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
