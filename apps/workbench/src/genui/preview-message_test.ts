import { assertEquals } from "@std/assert";
import {
  createPreviewLease,
  MAX_PREVIEW_MESSAGE_BYTES,
  parsePreviewMessage,
  rotatePreviewLease,
} from "./preview-message.ts";

const channel = "3ebaf681-975e-45ca-8c23-a5648b6611f9";
const artifact = "6570277e-e3ee-4bf8-a830-696d7abfeb8f";
const lease = {
  channel_token: channel,
  surface_id: "artifact-preview-main",
  renderer_generation: 4,
  lease_token: "277beef1-9ee5-497c-84c1-423ecc91dcb3",
  block_id: artifact,
  block_revision: 3,
};

Deno.test("preview messages accept only the bounded channel-bound vocabulary", () => {
  assertEquals(
    parsePreviewMessage({
      type: "hyper_term_preview_boot",
      schema_version: 1,
      ...lease,
    }, lease)?.type,
    "hyper_term_preview_boot",
  );
  assertEquals(
    parsePreviewMessage({
      type: "hyper_term_preview_ready",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 3,
      replay: true,
      target_event_sequence: 9,
    }, lease)?.type,
    "hyper_term_preview_ready",
  );
  assertEquals(
    parsePreviewMessage({
      type: "hyper_term_preview_error",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 3,
      message: "bounded failure",
      generated_line: 2,
      generated_column: 4,
    }, lease)?.type,
    "hyper_term_preview_error",
  );
  assertEquals(
    parsePreviewMessage({
      type: "hyper_term_preview_trace",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 3,
      event: {
        schema_version: 1,
        stream_id: "2af0b724-c062-4fb8-a21e-b44f88809298",
        client_sequence: 1,
        kind: "checkpoint",
        name: "security.probe",
        payload: { denied: true },
      },
    }, lease)?.type,
    "hyper_term_preview_trace",
  );
  assertEquals(
    parsePreviewMessage({
      type: "hyper_term_preview_quality_capture",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 3,
      artifact_digest: "a".repeat(64),
      observation: {
        capture_id: "narrow-zh-content-stress",
        viewport: { width: 390, height: 844 },
        color_scheme: "light",
        locale: "zh-CN",
        scenario: "content-stress",
        reduced_motion: false,
        document_width: 390,
        document_height: 844,
        element_count: 12,
        interactive_count: 2,
        clipped_count: 0,
        undersized_target_count: 0,
        low_contrast_count: 0,
        hidden_primary_action_count: 0,
        focus_target_count: 0,
        focus_visible_count: 0,
        content_fixture_digest: "c".repeat(64),
        content_fixture_target_count: 2,
        content_fixture_applied_count: 2,
        content_fixture_cjk_label_count: 1,
        content_fixture_long_content_count: 1,
        declared_state_target_count: 0,
        declared_state_applied_count: 0,
        declared_state_semantic_count: 0,
        console_error_count: 0,
        resource_failure_count: 0,
        layout_shift_milli: 0,
        semantic_digest: "b".repeat(64),
        samples: [],
      },
    }, lease)?.type,
    "hyper_term_preview_quality_capture",
  );
  assertEquals(
    parsePreviewMessage({
      type: "hyper_term_preview_quality_capture",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 3,
      artifact_digest: "a".repeat(64),
      observation: {
        capture_id: "desktop-light-state-error",
        viewport: { width: 1_280, height: 800 },
        color_scheme: "light",
        locale: "en",
        scenario: "state-error",
        reduced_motion: false,
        document_width: 1_280,
        document_height: 800,
        element_count: 4,
        interactive_count: 0,
        clipped_count: 0,
        undersized_target_count: 0,
        low_contrast_count: 0,
        hidden_primary_action_count: 0,
        focus_target_count: 0,
        focus_visible_count: 0,
        content_fixture_target_count: 0,
        content_fixture_applied_count: 0,
        content_fixture_cjk_label_count: 0,
        content_fixture_long_content_count: 0,
        declared_state_digest: "d".repeat(64),
        declared_state_target_count: 1,
        declared_state_applied_count: 1,
        declared_state_semantic_count: 1,
        console_error_count: 0,
        resource_failure_count: 0,
        layout_shift_milli: 0,
        semantic_digest: "b".repeat(64),
        samples: [],
      },
    }, lease)?.type,
    "hyper_term_preview_quality_capture",
  );
});

Deno.test("hostile preview envelopes fail closed without throwing", () => {
  const cycle: Record<string, unknown> = {};
  cycle.self = cycle;
  const rejected = [
    null,
    "message",
    [],
    cycle,
    {
      type: "hyper_term_preview_boot",
      schema_version: 1,
      ...lease,
      channel_token: "wrong",
    },
    {
      type: "hyper_term_preview_ready",
      schema_version: 2,
      ...lease,
      artifact_id: artifact,
      source_revision: 1,
    },
    {
      type: "hyper_term_preview_ready",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: -1,
    },
    {
      type: "hyper_term_preview_trace",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 1,
      event: { kind: "checkpoint" },
    },
    {
      type: "hyper_term_preview_quality_capture",
      schema_version: 1,
      ...lease,
      artifact_id: artifact,
      source_revision: 1,
      artifact_digest: "not-a-digest",
      observation: {},
    },
    {
      type: "hyper_term_preview_boot",
      schema_version: 1,
      ...lease,
      padding: "x".repeat(MAX_PREVIEW_MESSAGE_BYTES),
    },
  ];
  for (const value of rejected) {
    assertEquals(parsePreviewMessage(value, lease), undefined);
  }
});

Deno.test("stale or cross-block renderer leases fail closed", () => {
  const message = {
    type: "hyper_term_preview_ready",
    schema_version: 1,
    ...lease,
    artifact_id: artifact,
    source_revision: 3,
  };
  const rejectedLeases = [
    { ...lease, renderer_generation: lease.renderer_generation - 1 },
    { ...lease, lease_token: "expired-lease" },
    { ...lease, surface_id: "artifact-preview-other" },
    { ...lease, block_id: "different-block" },
    { ...lease, block_revision: lease.block_revision + 1 },
  ];
  for (const expected of rejectedLeases) {
    assertEquals(parsePreviewMessage(message, expected), undefined);
  }

  const bootstrap = createPreviewLease(channel, "artifact-preview-test");
  const rotated = rotatePreviewLease(bootstrap, artifact, 3);
  assertEquals(rotated.renderer_generation, 2);
  assertEquals(rotated.block_id, artifact);
  assertEquals(rotated.block_revision, 3);
  assertEquals(rotated.surface_id, bootstrap.surface_id);
  assertEquals(rotated.channel_token, bootstrap.channel_token);
  assertEquals(rotated.lease_token === bootstrap.lease_token, false);
});
