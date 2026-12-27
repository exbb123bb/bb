// Adapted from the shadcn/ui button, using bbui's native control styles.
import type { ComponentProps } from "react";
import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";
import { twMerge } from "tailwind-merge";

const buttonVariants = cva("inline-flex items-center justify-center gap-1.5 disabled:pointer-events-none", {
  variants: { variant: { plain: "", primary: "primary" } },
  defaultVariants: { variant: "plain" },
});

export function Button({
  className,
  variant,
  asChild = false,
  ...props
}: ComponentProps<"button"> & VariantProps<typeof buttonVariants> & { asChild?: boolean }) {
  const Component = asChild ? Slot : "button";
  return <Component data-slot="button" className={twMerge(buttonVariants({ variant }), className)} {...props} />;
}
