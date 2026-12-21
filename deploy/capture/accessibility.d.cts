// SPDX-License-Identifier: AGPL-3.0-or-later
import type { CDPSession, ElementHandle, Locator, Page } from 'playwright';

export class TargetChanged extends Error {}
export function validAccessibility(options: unknown): boolean;
export function validTarget(target: unknown): boolean;
export class SessionInputs {
  beforeWrite(editor: Locator | ElementHandle<Element>, text: string): Promise<void>;
  echoes(text: string): boolean;
  clear(): void;
}
export function sessionHTML(page: Page, inputs: SessionInputs): Promise<{ html: string; title: string }>;
export function accessPrompt(): number;
export class AccessibleControls {
  constructor(page: Page, cdp: CDPSession, inputs: SessionInputs);
  clear(): void;
  take(options: unknown): Promise<unknown>;
  target(target: unknown): Promise<ElementHandle<Element>>;
}
