import { type ClassValue, clsx } from "clsx";
import { twMerge } from "tailwind-merge";

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

// shadcn-svelte 生成组件的约定:辅助类型从 "$lib/utils.js" 导入(与 registry 模板一致)。
// 权威定义在 bits-ui(dist/shared),这里直接 re-export 保持单一来源。
export type {
  WithElementRef,
  WithoutChild,
  WithoutChildren,
  WithoutChildrenOrChild,
} from "bits-ui";

