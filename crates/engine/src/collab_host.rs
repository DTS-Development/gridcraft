//! What the host bridge needs of the ordered-stream client beyond [`crate::sync`]'s own calls: the
//! batch on its way (to match a refusal against it), sending it again after a `stale` refusal, and
//! the server's floor. Thin passes to [`craft_collab_ot::client::SyncClient`]; nothing when not syncing.

use crate::DocState;

impl DocState {
    /// The seq of my batch on its way to the server, if one is.
    pub fn sync_inflight_seq(&self) -> Option<u64> {
        self.sync.as_ref()?.client.resend().map(|b| b.seq)
    }

    /// My batch on its way was refused (`stale`, `missing-blob`): its edits go back in front of the
    /// waiting ones and go out again, as a new batch on the revision the page has now, with the
    /// transform log kept. `false` when no batch was on its way.
    pub fn sync_requeue(&mut self) -> bool {
        self.sync.as_mut().is_some_and(|st| st.client.requeue())
    }

    /// The floor a `collab-apply` names: transform material at or below it is dropped.
    pub fn sync_set_floor(&mut self, floor: u64) {
        if let Some(st) = self.sync.as_mut() {
            st.client.set_floor(floor);
        }
    }

    /// The floor the server's welcome (`collab-sync-state`) names, taken as it is.
    pub fn sync_welcome_floor(&mut self, floor: u64) {
        if let Some(st) = self.sync.as_mut() {
            st.client.welcome_floor(floor);
        }
    }
}
